//! STEP file loader that produces a [`MeshMeta`] for the shared mesh preview.
//!
//! Parsed with [`truck_stepio`] and tessellated with [`truck_meshalgo`].
//! Supports STEP assemblies using context-dependent shape representations.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

use glam::{DMat4, DVec3};
use truck_meshalgo::prelude::*;
use truck_stepio::r#in::alias::Curve3D;
use truck_stepio::r#in::ruststep::ast::{DataSection, EntityInstance, Name, Parameter, Record};
use truck_stepio::r#in::ruststep::tables::EntityTable;
use truck_stepio::r#in::{Axis2Placement3dHolder, Table, ruststep};

use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{MeshMeta, TriangleCount};
use crate::ui::preview::loading::MeshCancellation;
use crate::ui::preview::mesh::{self, MeshAccumulator};

const MAX_SAMPLED_EDGES: usize = 4096;
const CURVE_SAMPLE_INTERVALS: usize = 16;
const MAX_STEP_BYTES: usize = 64 * 1024 * 1024;
const FACES_PER_CHUNK: usize = 128;
const MAX_SHELL_FACES: usize = 50_000;
const MAX_KNOT_MULTIPLICITY: i64 = 1024;
const MAX_TOTAL_KNOTS: usize = 100_000;
const MAX_ASSEMBLY_DEPTH: usize = 32;
const MAX_ASSEMBLY_VISITS: usize = 100_000;

/// Load a STEP/STP file, tessellate its shells, and return mesh preview metadata.
pub fn load(entry: DirEntryMeta, cancel: &MeshCancellation) -> Result<MeshMeta, String> {
    cancel.check()?;
    let (title, file_id) = mesh::identity(&entry);
    let file =
        std::fs::File::open(&entry.path).map_err(|e| format!("failed to open STEP file: {e}"))?;
    let text = read_step(file, MAX_STEP_BYTES, cancel)?;
    // STEP text is not 50 B/tri, so the STL byte-size gate would raise the
    // cap for a large file that may contain only a few shells.
    parse_step(&text, title, file_id, mesh::PREVIEW_TRIANGLES, cancel)
}

fn read_step(
    reader: impl Read,
    max_bytes: usize,
    cancel: &MeshCancellation,
) -> Result<String, String> {
    let bytes = cancel
        .read_bounded(reader, max_bytes as u64)
        .map_err(|e| format!("failed to read STEP file: {e}"))?
        .ok_or_else(|| format!("STEP preview disabled for files larger than {max_bytes} bytes"))?;
    String::from_utf8(bytes).map_err(|e| format!("STEP file is not valid UTF-8: {e}"))
}

fn parse_step(
    step: &str,
    title: String,
    file_id: Arc<str>,
    cap: usize,
    cancel: &MeshCancellation,
) -> Result<MeshMeta, String> {
    cancel.check()?;
    let exchange =
        ruststep::parser::parse(step).map_err(|e| format!("failed to parse STEP file: {e}"))?;
    cancel.check()?;
    if exchange.data.len() != 1 {
        return Err("STEP preview disabled: expected one DATA section".into());
    }
    let data = &exchange.data[0];
    validate_bspline_knots(data)?;
    let mut table = Table::from_data_section(data);
    table.dummy.clear();
    table.dummy.shrink_to_fit();
    let instances = assembly_instances(data, &table, cancel)?;
    drop(exchange);
    cancel.check()?;
    if table.shell.is_empty() {
        return Err("STEP file contains no shells to tessellate".into());
    }

    // `shell` is a HashMap, so values() order changes across processes.
    let (mut instances, mut counted_all) = instances.unwrap_or_else(|| {
        let shell_ids: Vec<u64> = table.shell.keys().copied().collect();
        (
            shell_ids
                .into_iter()
                .map(|shell| (shell, DMat4::IDENTITY))
                .collect(),
            true,
        )
    });
    // Group by shell ID so each shell is converted and tessellated at most once
    // without retaining multiple polygons in memory.
    instances.sort_by_key(|(shell, _)| *shell);

    let mut acc = MeshAccumulator::with_cap(cap);
    // STEP coordinates are often far from the origin, and f32 ulps there are
    // larger than the part. Vertices are translated by a point on the part in
    // f64 before the f32 cast; `finish` then recenters on the f32 AABB.
    let mut origin: Option<DVec3> = None;
    let mut triangle_count = 0usize;
    for group in instances.chunk_by(|a, b| a.0 == b.0) {
        cancel.check()?;
        if acc.is_full() {
            counted_all = false;
            break;
        }
        let shell = &table.shell[&group[0].0];
        if shell.cfs_faces.len() > MAX_SHELL_FACES {
            return Err(format!(
                "STEP preview disabled: shell exceeds {MAX_SHELL_FACES} faces"
            ));
        }
        let mut compressed = table
            .to_compressed_shell(shell)
            .map_err(|e| format!("failed to convert STEP shell: {e}"))?;
        let stride = compressed.edges.len().div_ceil(MAX_SAMPLED_EDGES).max(1);
        let curves = compressed
            .edges
            .iter()
            .step_by(stride)
            .map(|edge| &edge.curve);
        let tol = tessellation_tolerance(&compressed.vertices, curves);
        let mut faces = std::mem::take(&mut compressed.faces);
        while !faces.is_empty() {
            cancel.check()?;
            if acc.is_full() {
                counted_all = false;
                break;
            }
            let take = faces.len().min(FACES_PER_CHUNK);
            compressed.faces = faces.drain(..take).collect();
            let poly = compressed.robust_triangulation(tol).to_polygon();
            cancel.check()?;
            for &(_, transform) in group {
                if origin.is_none() {
                    origin = poly
                        .positions()
                        .iter()
                        .map(|p| transform.transform_point3(dvec3(p)))
                        .find(|p| p.is_finite());
                }
                let Some(origin) = origin else {
                    continue;
                };
                if !collect_polygon(
                    &poly,
                    transform,
                    origin,
                    &mut acc,
                    &mut triangle_count,
                    cancel,
                )? {
                    counted_all = false;
                    break;
                }
            }
        }
    }

    // `triangle_count` includes the shell that crossed the cap, not shells
    // that were never tessellated, so it is a lower bound when `!counted_all`.
    let count = if counted_all {
        TriangleCount::Exact(triangle_count)
    } else {
        TriangleCount::AtLeast(triangle_count)
    };
    acc.finish(title, file_id, "STEP", count)
}

fn tessellation_tolerance<'a>(
    vertices: &[Point3],
    curves: impl Iterator<Item = &'a Curve3D>,
) -> f64 {
    let samples = curves
        .filter_map(|curve| {
            let (start, end) = curve.try_range_tuple()?;
            (start.is_finite() && end.is_finite()).then_some((curve, start, end))
        })
        .flat_map(|(curve, start, end)| {
            (0..=CURVE_SAMPLE_INTERVALS).map(move |i| {
                let t = i as f64 / CURVE_SAMPLE_INTERVALS as f64;
                curve.subs(start * (1.0 - t) + end * t)
            })
        });
    let diameter = vertices
        .iter()
        .copied()
        .chain(samples)
        .filter(|p| p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
        .collect::<BoundingBox<_>>()
        .diameter();
    if !diameter.is_finite() || diameter <= 0.0 {
        return 0.05;
    }
    (diameter * 0.005).max(TOLERANCE * 2.0)
}

/// Push triangles until the accumulator is full. Faces past the cap are
/// counted but not copied. The tessellator has already materialized the shell.
/// Returns `false` when any face was left out.
fn collect_polygon(
    poly: &PolygonMesh,
    transform: DMat4,
    origin: DVec3,
    acc: &mut MeshAccumulator,
    triangle_count: &mut usize,
    cancel: &MeshCancellation,
) -> Result<bool, String> {
    let positions = poly.positions();
    let normals = poly.normals();
    let faces = poly.tri_faces();
    acc.reserve_triangles(faces.len());
    let mut stored_all = true;
    for (index, face) in faces.iter().enumerate() {
        if index.is_multiple_of(1024) {
            cancel.check()?;
        }
        *triangle_count += 1;
        if acc.is_full() {
            stored_all = false;
            continue;
        }
        let [v0, v1, v2] = face.map(|corner| {
            (transform.transform_point3(dvec3(&positions[corner.pos])) - origin)
                .as_vec3()
                .to_array()
        });
        let corner_normals = face.map(|corner| {
            corner.nor.and_then(|i| normals.get(i)).map(|n| {
                transform
                    .transform_vector3(DVec3::new(n.x, n.y, n.z))
                    .as_vec3()
                    .to_array()
            })
        });
        // Non-finite corners are rejected and recorded as skipped here.
        acc.push_triangle_with_normals(corner_normals, v0, v1, v2);
    }
    Ok(stored_all)
}

fn dvec3(p: &Point3) -> DVec3 {
    DVec3::new(p.x, p.y, p.z)
}

/// Reject negative or huge B-spline knot multiplicities before `truck-stepio`
/// expands them into `KnotVec` allocations.
fn validate_bspline_knots(data: &DataSection) -> Result<(), String> {
    for entity in &data.entities {
        let complex = matches!(entity, EntityInstance::Complex { .. });
        let (rec, indices): (&Record, &[usize]) =
            if let Some(rec) = find_record(entity, "B_SPLINE_CURVE_WITH_KNOTS") {
                (rec, if complex { &[0] } else { &[6] })
            } else if let Some(rec) = find_record(entity, "B_SPLINE_SURFACE_WITH_KNOTS") {
                (rec, if complex { &[0, 1] } else { &[8, 9] })
            } else {
                continue;
            };
        let params = record_params(rec)?;
        for &idx in indices {
            let Some(Parameter::List(values)) = params.get(idx) else {
                continue;
            };
            let mut total = 0usize;
            for v in values {
                let Parameter::Integer(m) = *v else {
                    continue;
                };
                if !(1..=MAX_KNOT_MULTIPLICITY).contains(&m) {
                    return Err("STEP preview disabled: invalid B-spline knot multiplicity".into());
                }
                total = total.saturating_add(m as usize);
                if total > MAX_TOTAL_KNOTS {
                    return Err("STEP preview disabled: B-spline knot count exceeds limit".into());
                }
            }
        }
    }
    Ok(())
}

type ShellInstance = (u64, DMat4);

#[derive(Default)]
struct AssemblyComponent {
    shells: BTreeSet<u64>,
    children: Vec<(usize, DMat4)>,
}

fn entity_id(entity: &EntityInstance) -> u64 {
    match entity {
        EntityInstance::Simple { id, .. } | EntityInstance::Complex { id, .. } => *id,
    }
}

fn find_record<'a>(entity: &'a EntityInstance, name: &str) -> Option<&'a Record> {
    match entity {
        EntityInstance::Simple { record, .. } => (record.name == name).then_some(record),
        EntityInstance::Complex { subsuper, .. } => subsuper.0.iter().find(|r| r.name == name),
    }
}

fn record_params(record: &Record) -> Result<&[Parameter], String> {
    match &record.parameter {
        Parameter::List(values) => Ok(values),
        _ => Err(format!("invalid STEP {} parameters", record.name)),
    }
}

fn as_entity_ref(param: &Parameter) -> Result<u64, String> {
    match param {
        Parameter::Ref(Name::Entity(id)) => Ok(*id),
        _ => Err("invalid STEP assembly reference".into()),
    }
}

fn ref_at(params: &[Parameter], idx: usize) -> Result<u64, String> {
    params
        .get(idx)
        .ok_or_else(|| "invalid STEP assembly reference".to_string())
        .and_then(as_entity_ref)
}

fn lookup_params<'a>(
    entities: &HashMap<u64, &'a EntityInstance>,
    id: u64,
    name: &str,
) -> Result<&'a [Parameter], String> {
    entities
        .get(&id)
        .and_then(|e| find_record(e, name))
        .ok_or_else(|| format!("STEP assembly expected {name} at #{id}"))
        .and_then(record_params)
}

fn axis_placement(table: &Table, id: u64) -> Result<DMat4, String> {
    let axis = EntityTable::<Axis2Placement3dHolder>::get_owned(table, id)
        .map_err(|e| format!("invalid STEP assembly placement #{id}: {e}"))?;
    let vec = |v: &[f64]| (v.len() >= 3).then(|| DVec3::new(v[0], v[1], v[2]));
    let origin = vec(&axis.location.coordinates)
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("invalid STEP assembly placement #{id}"))?;
    let z = axis
        .axis
        .as_ref()
        .map_or(Some(DVec3::Z), |d| vec(&d.direction_ratios))
        .and_then(DVec3::try_normalize)
        .ok_or_else(|| format!("invalid STEP assembly placement #{id}"))?;
    let x_hint = axis
        .ref_direction
        .as_ref()
        .map_or_else(
            || {
                Some(if z.dot(DVec3::X).abs() > 0.999 {
                    DVec3::Y
                } else {
                    DVec3::X
                })
            },
            |d| vec(&d.direction_ratios),
        )
        .and_then(DVec3::try_normalize)
        .ok_or_else(|| format!("invalid STEP assembly placement #{id}"))?;
    let x = (x_hint - x_hint.dot(z) * z)
        .try_normalize()
        .ok_or_else(|| format!("invalid STEP assembly placement #{id}"))?;
    Ok(DMat4::from_cols(
        x.extend(0.0),
        z.cross(x).extend(0.0),
        z.extend(0.0),
        origin.extend(1.0),
    ))
}

/// Resolve placed `(shell_id, transform)` instances, or `None` for non-assembly STEP files.
fn assembly_instances(
    data: &DataSection,
    table: &Table,
    cancel: &MeshCancellation,
) -> Result<Option<(Vec<ShellInstance>, bool)>, String> {
    if data
        .entities
        .iter()
        .any(|e| find_record(e, "MAPPED_ITEM").is_some())
    {
        return Err("STEP preview disabled: mapped assembly instances are not supported".into());
    }
    let mut contexts: Vec<_> = data
        .entities
        .iter()
        .filter_map(|e| {
            find_record(e, "CONTEXT_DEPENDENT_SHAPE_REPRESENTATION").map(|r| (entity_id(e), r))
        })
        .collect();
    contexts.sort_unstable_by_key(|(id, _)| *id);
    if contexts.is_empty() {
        if data
            .entities
            .iter()
            .any(|e| find_record(e, "NEXT_ASSEMBLY_USAGE_OCCURRENCE").is_some())
        {
            return Err("STEP preview disabled: assembly placements are not supported".into());
        }
        return Ok(None);
    }

    let entities: HashMap<_, _> = data.entities.iter().map(|e| (entity_id(e), e)).collect();
    let shapes: BTreeMap<_, _> = entities
        .iter()
        .filter_map(|(&id, &e)| {
            let subtype = [
                "SHAPE_REPRESENTATION",
                "ADVANCED_BREP_SHAPE_REPRESENTATION",
                "FACETED_BREP_SHAPE_REPRESENTATION",
                "MANIFOLD_SURFACE_SHAPE_REPRESENTATION",
                "GEOMETRICALLY_BOUNDED_SURFACE_SHAPE_REPRESENTATION",
            ]
            .iter()
            .find_map(|name| find_record(e, name))?;
            // Complex representations store inherited (name, items, context) on REPRESENTATION.
            Some((id, find_record(e, "REPRESENTATION").unwrap_or(subtype)))
        })
        .collect();

    let mut links: HashMap<u64, Vec<u64>> = HashMap::new();
    for entity in &data.entities {
        if find_record(entity, "SHAPE_REPRESENTATION_RELATIONSHIP").is_some()
            && find_record(entity, "REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION").is_none()
            && let Some(rel) = find_record(entity, "REPRESENTATION_RELATIONSHIP")
                .or_else(|| find_record(entity, "SHAPE_REPRESENTATION_RELATIONSHIP"))
        {
            let p = record_params(rel)?;
            let (a, b) = (ref_at(p, 2)?, ref_at(p, 3)?);
            if shapes.contains_key(&a) && shapes.contains_key(&b) {
                links.entry(a).or_default().push(b);
                links.entry(b).or_default().push(a);
            }
        }
    }

    // Group linked shape representations (e.g. SHAPE_REPRESENTATION <-> ADVANCED_BREP_SHAPE_REPRESENTATION).
    let mut group_of = HashMap::new();
    let mut components = Vec::<AssemblyComponent>::new();
    for &id in shapes.keys() {
        if group_of.contains_key(&id) {
            continue;
        }
        let group = components.len();
        let mut comp = AssemblyComponent::default();
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if group_of.insert(cur, group).is_some() {
                continue;
            }
            if let Some(Parameter::List(items)) = record_params(shapes[&cur])?.get(1) {
                for item in items {
                    let item_id = as_entity_ref(item)?;
                    if table.shell.contains_key(&item_id) {
                        comp.shells.insert(item_id);
                    } else if let Some(ent) = entities.get(&item_id) {
                        if let Some(brep) = find_record(ent, "BREP_WITH_VOIDS") {
                            let p = record_params(brep)?;
                            let (outer, voids) = if matches!(ent, EntityInstance::Complex { .. }) {
                                let outer = find_record(ent, "MANIFOLD_SOLID_BREP")
                                    .and_then(|m| record_params(m).ok())
                                    .and_then(|mp| ref_at(mp, 0).ok());
                                (outer, p.first())
                            } else {
                                (ref_at(p, 1).ok(), p.get(2))
                            };
                            if let Some(outer) = outer
                                && table.shell.contains_key(&outer)
                            {
                                comp.shells.insert(outer);
                            }
                            if let Some(Parameter::List(voids)) = voids {
                                for v in voids {
                                    let v_id = as_entity_ref(v)?;
                                    if table.shell.contains_key(&v_id) {
                                        comp.shells.insert(v_id);
                                    } else if let Ok(op) =
                                        lookup_params(&entities, v_id, "ORIENTED_CLOSED_SHELL")
                                    {
                                        let shell = ref_at(op, 2)?;
                                        if table.shell.contains_key(&shell) {
                                            comp.shells.insert(shell);
                                        }
                                    }
                                }
                            }
                        } else if let Some(brep) = find_record(ent, "MANIFOLD_SOLID_BREP")
                            .or_else(|| find_record(ent, "FACETED_BREP"))
                        {
                            let idx = usize::from(!matches!(ent, EntityInstance::Complex { .. }));
                            let shell = ref_at(record_params(brep)?, idx)?;
                            if table.shell.contains_key(&shell) {
                                comp.shells.insert(shell);
                            }
                        } else if let Some(model) = find_record(ent, "SHELL_BASED_SURFACE_MODEL")
                            && let Some(Parameter::List(refs)) = record_params(model)?
                                .get(usize::from(!matches!(ent, EntityInstance::Complex { .. })))
                        {
                            for r in refs {
                                let shell = as_entity_ref(r)?;
                                if table.shell.contains_key(&shell) {
                                    comp.shells.insert(shell);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(neighbors) = links.get(&cur) {
                stack.extend(
                    neighbors
                        .iter()
                        .copied()
                        .filter(|n| !group_of.contains_key(n)),
                );
            }
        }
        components.push(comp);
    }

    let mut products = HashMap::new();
    for entity in &data.entities {
        if let Some(def) = find_record(entity, "SHAPE_DEFINITION_REPRESENTATION") {
            let p = record_params(def)?;
            let Some(&group) = group_of.get(&ref_at(p, 1)?) else {
                continue;
            };
            let prod = ref_at(
                lookup_params(&entities, ref_at(p, 0)?, "PRODUCT_DEFINITION_SHAPE")?,
                2,
            )?;
            products.insert(group, prod);
        }
    }

    let mut children = HashSet::new();
    let mut parents = BTreeSet::new();
    for (_, ctx) in contexts {
        cancel.check()?;
        let p = record_params(ctx)?;
        let rel_id = ref_at(p, 0)?;
        let occ_id = ref_at(
            lookup_params(&entities, ref_at(p, 1)?, "PRODUCT_DEFINITION_SHAPE")?,
            2,
        )?;
        let occ = lookup_params(&entities, occ_id, "NEXT_ASSEMBLY_USAGE_OCCURRENCE")?;
        let (parent_prod, child_prod) = (ref_at(occ, 3)?, ref_at(occ, 4)?);

        let rel = lookup_params(&entities, rel_id, "REPRESENTATION_RELATIONSHIP")?;
        let first = *group_of
            .get(&ref_at(rel, 2)?)
            .ok_or("unsupported STEP assembly representation")?;
        let second = *group_of
            .get(&ref_at(rel, 3)?)
            .ok_or("unsupported STEP assembly representation")?;
        let xform_id = ref_at(
            lookup_params(
                &entities,
                rel_id,
                "REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION",
            )?,
            0,
        )?;
        let idt = lookup_params(&entities, xform_id, "ITEM_DEFINED_TRANSFORMATION")?;
        let first_to_second = axis_placement(table, ref_at(idt, 3)?)?
            * axis_placement(table, ref_at(idt, 2)?)?.inverse();

        let (parent, child, transform) = if products.get(&first) == Some(&child_prod)
            && products.get(&second) == Some(&parent_prod)
        {
            (second, first, first_to_second)
        } else if products.get(&first) == Some(&parent_prod)
            && products.get(&second) == Some(&child_prod)
        {
            (first, second, first_to_second.inverse())
        } else {
            return Err("STEP assembly relationship does not match its products".into());
        };
        components[parent].children.push((child, transform));
        parents.insert(parent);
        children.insert(child);
    }

    if parents.iter().all(|id| children.contains(id)) {
        return Err("STEP assembly has no root (possibly cyclic)".into());
    }
    let roots: Vec<_> = (0..components.len())
        .filter(|id| {
            !children.contains(id)
                && (!components[*id].shells.is_empty() || !components[*id].children.is_empty())
        })
        .collect();
    let (mut result, mut ancestry, mut visits) = (Vec::new(), Vec::new(), 0);
    for root in roots {
        if !walk_assembly(
            &components,
            root,
            DMat4::IDENTITY,
            cancel,
            &mut ancestry,
            &mut visits,
            &mut result,
        )? {
            return Ok(Some((result, false)));
        }
    }
    Ok(Some((result, true)))
}

fn walk_assembly(
    components: &[AssemblyComponent],
    id: usize,
    transform: DMat4,
    cancel: &MeshCancellation,
    ancestry: &mut Vec<usize>,
    visits: &mut usize,
    out: &mut Vec<ShellInstance>,
) -> Result<bool, String> {
    cancel.check()?;
    if *visits >= MAX_ASSEMBLY_VISITS {
        return Ok(false);
    }
    *visits += 1;
    if ancestry.contains(&id) {
        return Err("STEP assembly contains a cycle".into());
    }
    if ancestry.len() >= MAX_ASSEMBLY_DEPTH {
        return Err("STEP assembly exceeds the maximum nesting depth".into());
    }
    ancestry.push(id);
    for &shell in &components[id].shells {
        if out.len() >= MAX_ASSEMBLY_VISITS {
            return Ok(false);
        }
        out.push((shell, transform));
    }
    for &(child, local) in &components[id].children {
        if !walk_assembly(
            components,
            child,
            transform * local,
            cancel,
            ancestry,
            visits,
            out,
        )? {
            return Ok(false);
        }
    }
    ancestry.pop();
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use truck_modeling::{Solid, builder};
    use truck_stepio::out::{CompleteStepDisplay, StepHeaderDescriptor, StepModels};

    #[test]
    fn step_input_size_is_bounded() {
        let cancel = MeshCancellation::default();
        let mut reader = std::io::Cursor::new(b"123456789");
        let err = read_step(&mut reader, 4, &cancel).unwrap_err();
        assert!(err.contains("preview disabled"), "{err}");
        assert_eq!(reader.position(), 5);
        assert_eq!(read_step(&b"1234"[..], 4, &cancel).unwrap(), "1234");
        assert!(
            read_step(&b"\xff"[..], 4, &cancel)
                .unwrap_err()
                .contains("UTF-8")
        );
        let (sender, cancelled) = MeshCancellation::test_pair();
        sender.send(()).unwrap();
        assert!(
            read_step(&b"1234"[..], 4, &cancelled)
                .unwrap_err()
                .contains("cancelled")
        );
    }

    #[test]
    fn rejects_unsupported_assembly_records_without_matching_strings() {
        let cancel = MeshCancellation::default();
        let step = step_text(&[box_solid(Point3::origin(), Vector3::new(1.0, 1.0, 1.0))]);
        let end = step.rfind("ENDSEC;").unwrap();
        for entity in [
            "#999999=NEXT_ASSEMBLY_USAGE_OCCURRENCE('1','','',#1,#1,$);\n",
            "#999999=MAPPED_ITEM('',#1,#2);\n",
        ] {
            let mut assembly = step.clone();
            assembly.insert_str(end, entity);
            let err = parse_step(&assembly, "a".into(), Arc::from("a"), 10, &cancel).unwrap_err();
            assert!(err.contains("not supported"), "{err}");
        }
        let mut ordinary = step.clone();
        ordinary.insert_str(
            end,
            "#999998=FOO('MAPPED_ITEM');\n#999999=B_SPLINE_CURVE_WITH_KNOTS('',1,(#1,#2),.UNSPECIFIED.,.F.,.F.,(2,2),(0,1),.UNSPECIFIED.);\n",
        );
        assert!(parse_step(&ordinary, "a".into(), Arc::from("a"), 100, &cancel).is_ok());

        for bad_knot in [
            "#999999=B_SPLINE_CURVE_WITH_KNOTS('',1,(#1,#2),.UNSPECIFIED.,.F.,.F.,(-1,2),(0.,1.),.UNSPECIFIED.);\n",
            "#999999=B_SPLINE_CURVE_WITH_KNOTS('',1,(#1,#2),.UNSPECIFIED.,.F.,.F.,(100000000,2),(0.,1.),.UNSPECIFIED.);\n",
        ] {
            let mut bad = step.clone();
            bad.insert_str(end, bad_knot);
            let err = parse_step(&bad, "a".into(), Arc::from("a"), 10, &cancel).unwrap_err();
            assert!(err.contains("knot multiplicity"), "{err}");
        }
    }

    #[test]
    fn renders_placed_assembly_occurrences() {
        let mut step = step_text(&[box_solid(Point3::origin(), Vector3::new(1.0, 1.0, 1.0))]);
        let shell = *Table::from_step(&step)
            .unwrap()
            .shell
            .keys()
            .next()
            .unwrap();
        let records = format!(
            r#"
#900001=CARTESIAN_POINT('',(3.,0.,0.));
#900002=CARTESIAN_POINT('',(8.,0.,0.));
#900003=CARTESIAN_POINT('',(0.,10.,0.));
#900004=DIRECTION('',(0.,0.,1.));
#900005=DIRECTION('',(1.,0.,0.));
#900006=DIRECTION('',(0.,1.,0.));
#900007=AXIS2_PLACEMENT_3D('',#900001,#900004,#900005);
#900008=AXIS2_PLACEMENT_3D('',#900002,#900004,#900005);
#900009=AXIS2_PLACEMENT_3D('',#900003,#900004,#900006);
#900010=SHAPE_REPRESENTATION('',(#900008,#900009),#1);
#900011=SHAPE_REPRESENTATION('',(#900007),#1);
#900012=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#900013),#1);
#900013=MANIFOLD_SOLID_BREP('',#{shell});
#900014=SHAPE_REPRESENTATION_RELATIONSHIP('','',#900011,#900012);
#900015=PRODUCT_DEFINITION_SHAPE('',$,#900030);
#900016=PRODUCT_DEFINITION_SHAPE('',$,#900031);
#900017=SHAPE_DEFINITION_REPRESENTATION(#900015,#900010);
#900018=SHAPE_DEFINITION_REPRESENTATION(#900016,#900011);
#900019=ITEM_DEFINED_TRANSFORMATION($,$,#900007,#900008);
#900020=ITEM_DEFINED_TRANSFORMATION($,$,#900007,#900009);
#900021=(REPRESENTATION_RELATIONSHIP($,$,#900011,#900010) REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#900019) SHAPE_REPRESENTATION_RELATIONSHIP());
#900022=(REPRESENTATION_RELATIONSHIP($,$,#900011,#900010) REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#900020) SHAPE_REPRESENTATION_RELATIONSHIP());
#900023=NEXT_ASSEMBLY_USAGE_OCCURRENCE('','','',#900030,#900031,$);
#900024=NEXT_ASSEMBLY_USAGE_OCCURRENCE('','','',#900030,#900031,$);
#900025=PRODUCT_DEFINITION_SHAPE($,$,#900023);
#900026=PRODUCT_DEFINITION_SHAPE($,$,#900024);
#900027=CONTEXT_DEPENDENT_SHAPE_REPRESENTATION(#900021,#900025);
#900028=CONTEXT_DEPENDENT_SHAPE_REPRESENTATION(#900022,#900026);
"#
        );
        step.insert_str(step.rfind("ENDSEC;").unwrap(), &records);
        let mesh = parse(&step, mesh::PREVIEW_TRIANGLES);
        for (got, expected) in mesh.extents.into_iter().zip([7.0, 8.0, 1.0]) {
            assert!((got - expected).abs() < 1e-4, "{got} != {expected}");
        }
        assert!(matches!(mesh.triangle_count, TriangleCount::Exact(n) if n >= 24));
        assert!(matches!(
            parse(&step, 1).triangle_count,
            TriangleCount::AtLeast(_)
        ));

        let reversed = step
            .replace("#900019=ITEM_DEFINED_TRANSFORMATION($,$,#900007,#900008);", "#900019=ITEM_DEFINED_TRANSFORMATION($,$,#900008,#900007);")
            .replace("REPRESENTATION_RELATIONSHIP($,$,#900011,#900010) REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#900019)", "REPRESENTATION_RELATIONSHIP($,$,#900010,#900011) REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#900019)");
        for (got, expected) in parse(&reversed, mesh::PREVIEW_TRIANGLES)
            .extents
            .into_iter()
            .zip([7.0, 8.0, 1.0])
        {
            assert!((got - expected).abs() < 1e-4, "{got} != {expected}");
        }

        // Complex non-transforming SHAPE_REPRESENTATION_RELATIONSHIP, complex
        // SHAPE_REPRESENTATION, and complex BREP_WITH_VOIDS.
        let complex_void = step
            .replace(
                "#900012=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#900013),#1);",
                "#900012=(ADVANCED_BREP_SHAPE_REPRESENTATION() REPRESENTATION('',(#900013),#1) SHAPE_REPRESENTATION());",
            )
            .replace(
                "#900014=SHAPE_REPRESENTATION_RELATIONSHIP('','',#900011,#900012);",
                "#900014=(REPRESENTATION_RELATIONSHIP('','',#900011,#900012) SHAPE_REPRESENTATION_RELATIONSHIP());",
            )
            .replace(
                &format!("#900013=MANIFOLD_SOLID_BREP('',#{shell});"),
                &format!(
                    "#900013=(BREP_WITH_VOIDS((#900029)) MANIFOLD_SOLID_BREP(#{shell}) REPRESENTATION_ITEM(''));\n#900029=ORIENTED_CLOSED_SHELL('',*,#{shell},.F.);"
                ),
            );
        for (got, expected) in parse(&complex_void, mesh::PREVIEW_TRIANGLES)
            .extents
            .into_iter()
            .zip([7.0, 8.0, 1.0])
        {
            assert!((got - expected).abs() < 1e-4, "{got} != {expected}");
        }

        // Complex MANIFOLD_SOLID_BREP and SHELL_BASED_SURFACE_MODEL use index 0.
        for replacement in [
            format!(
                "#900013=(MANIFOLD_SOLID_BREP(#{shell}) REPRESENTATION_ITEM('') SOLID_MODEL());"
            ),
            format!(
                "#900013=(GEOMETRIC_REPRESENTATION_ITEM() REPRESENTATION_ITEM('') SHELL_BASED_SURFACE_MODEL((#{shell})));"
            ),
        ] {
            let complex_solid = step.replace(
                &format!("#900013=MANIFOLD_SOLID_BREP('',#{shell});"),
                &replacement,
            );
            for (got, expected) in parse(&complex_solid, mesh::PREVIEW_TRIANGLES)
                .extents
                .into_iter()
                .zip([7.0, 8.0, 1.0])
            {
                assert!((got - expected).abs() < 1e-4, "{got} != {expected}");
            }
        }

        // Standalone top-level product alongside an assembly is preserved.
        let mut with_standalone = step_text(&[
            box_solid(Point3::origin(), Vector3::new(1.0, 1.0, 1.0)),
            box_solid(Point3::new(20.0, 0.0, 0.0), Vector3::new(1.0, 1.0, 1.0)),
        ]);
        let mut shells: Vec<u64> = Table::from_step(&with_standalone)
            .unwrap()
            .shell
            .keys()
            .copied()
            .collect();
        shells.sort_unstable();
        let extra = format!(
            "{}\n#900050=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#900051),#1);\n#900051=MANIFOLD_SOLID_BREP('',#{});\n",
            records.replace(&format!("#{shell}"), &format!("#{}", shells[0])),
            shells[1]
        );
        with_standalone.insert_str(with_standalone.rfind("ENDSEC;").unwrap(), &extra);
        let mesh = parse(&with_standalone, mesh::PREVIEW_TRIANGLES);
        assert!((mesh.extents[0] - 22.0).abs() < 1e-4, "{:?}", mesh.extents);

        let cyclic = step.replace(
            "#900024=NEXT_ASSEMBLY_USAGE_OCCURRENCE('','','',#900030,#900031,$);",
            "#900024=NEXT_ASSEMBLY_USAGE_OCCURRENCE('','','',#900031,#900030,$);",
        );
        let err = parse_step(
            &cyclic,
            "c".into(),
            Arc::from("c"),
            100,
            &MeshCancellation::default(),
        )
        .unwrap_err();
        assert!(err.contains("cyclic"), "{err}");
    }

    fn box_solid(corner: Point3, size: Vector3) -> Solid {
        let v = builder::vertex(corner);
        let e = builder::tsweep(&v, Vector3::new(size.x, 0.0, 0.0));
        let f = builder::tsweep(&e, Vector3::new(0.0, size.y, 0.0));
        builder::tsweep(&f, Vector3::new(0.0, 0.0, size.z))
    }

    fn step_text(solids: &[Solid]) -> String {
        let compressed: Vec<_> = solids.iter().map(Solid::compress).collect();
        CompleteStepDisplay::new(
            StepModels::from_iter(&compressed),
            StepHeaderDescriptor {
                file_name: "test.step".into(),
                ..Default::default()
            },
        )
        .to_string()
    }

    fn parse(step: &str, cap: usize) -> MeshMeta {
        parse_step(
            step,
            "test.step".into(),
            Arc::from("test.step"),
            cap,
            &MeshCancellation::default(),
        )
        .unwrap()
    }

    #[test]
    fn parse_modeled_cube() {
        let step = step_text(&[box_solid(
            Point3::new(0.0, 0.0, 0.0),
            Vector3::new(1.0, 1.0, 1.0),
        )]);
        let mesh = parse(&step, mesh::PREVIEW_TRIANGLES);
        assert_eq!(mesh.format, "STEP");
        assert!(
            matches!(mesh.triangle_count, TriangleCount::Exact(n) if n >= 12),
            "expected a tessellated cube, got {:?}",
            mesh.triangle_count
        );
        assert!(!mesh.vertices.is_empty());
        assert!(!mesh.is_truncated());
    }

    #[test]
    fn far_origin_cube_keeps_its_size() {
        let step = step_text(&[box_solid(
            Point3::new(1.0e8, -2.0e8, 3.0e8),
            Vector3::new(1.0, 1.0, 1.0),
        )]);
        let mesh = parse(&step, mesh::PREVIEW_TRIANGLES);
        for extent in mesh.extents {
            assert!(
                (extent - 1.0).abs() < 1.0e-3,
                "far STEP cube collapsed to extent {extent}"
            );
        }
    }

    #[test]
    fn capped_preview_keeps_the_lowest_shell_id() {
        let step = step_text(&[
            box_solid(Point3::new(0.0, 0.0, 0.0), Vector3::new(1.0, 1.0, 1.0)),
            box_solid(Point3::new(20.0, 0.0, 0.0), Vector3::new(5.0, 1.0, 1.0)),
        ]);

        let table = Table::from_step(&step).expect("step");
        let mut ids: Vec<u64> = table.shell.keys().copied().collect();
        ids.sort_unstable();
        assert!(ids.len() >= 2, "expected two shells, got {}", ids.len());

        let mesh = parse(&step, 1);
        assert_eq!(mesh.displayed_triangles(), 1);
        assert!(matches!(mesh.triangle_count, TriangleCount::AtLeast(n) if n > 1));
        assert!(mesh.is_truncated());

        let compressed = table.to_compressed_shell(&table.shell[&ids[0]]).unwrap();
        let tol = tessellation_tolerance(
            &compressed.vertices,
            compressed.edges.iter().map(|edge| &edge.curve),
        );
        let poly = compressed.robust_triangulation(tol).to_polygon();
        let corners = poly.tri_faces()[0].map(|c| dvec3(&poly.positions()[c.pos]));
        let min = corners[0].min(corners[1]).min(corners[2]);
        let max = corners[0].max(corners[1]).max(corners[2]);
        let expected = (max - min).to_array();
        for (axis, (got, exp)) in mesh.extents.iter().zip(expected).enumerate() {
            assert!(
                (got - exp).abs() < 1.0e-3,
                "axis {axis}: preview {got} != lowest shell {exp}"
            );
        }
    }

    #[test]
    fn short_wide_cylinder_uses_curved_extent_for_tolerance() {
        let step = r#"ISO-10303-21;
HEADER;
FILE_DESCRIPTION(('test'), '2;1');
FILE_NAME('cylinder.step', '', (''), (''), '', '', '');
FILE_SCHEMA(('AUTOMOTIVE_DESIGN'));
ENDSEC;
DATA;
#1 = CLOSED_SHELL('', (#2, #3, #4));
#2 = FACE_SURFACE('', (#5), #8, .F.);
#3 = FACE_SURFACE('', (#6), #9, .T.);
#4 = FACE_SURFACE('', (#7), #10, .T.);
#5 = FACE_BOUND('', #11, .T.);
#6 = FACE_BOUND('', #12, .T.);
#7 = FACE_BOUND('', #13, .T.);
#8 = PLANE('', #14);
#9 = CYLINDRICAL_SURFACE('', #14, 10.);
#10 = PLANE('', #15);
#11 = EDGE_LOOP('', (#16));
#12 = EDGE_LOOP('', (#17, #18, #19, #20));
#13 = EDGE_LOOP('', (#21));
#16 = ORIENTED_EDGE('', *, *, #22, .F.);
#17 = ORIENTED_EDGE('', *, *, #22, .T.);
#18 = ORIENTED_EDGE('', *, *, #24, .T.);
#19 = ORIENTED_EDGE('', *, *, #23, .F.);
#20 = ORIENTED_EDGE('', *, *, #24, .F.);
#21 = ORIENTED_EDGE('', *, *, #23, .T.);
#22 = EDGE_CURVE('', #25, #25, #27, .T.);
#23 = EDGE_CURVE('', #26, #26, #28, .T.);
#24 = EDGE_CURVE('', #25, #26, #29, .T.);
#25 = VERTEX_POINT('', #30);
#26 = VERTEX_POINT('', #31);
#27 = CIRCLE('', #14, 10.);
#28 = CIRCLE('', #15, 10.);
#29 = LINE('', #30, #32);
#30 = CARTESIAN_POINT('', (10., 0., 0.));
#31 = CARTESIAN_POINT('', (10., 0., 0.1));
#32 = VECTOR('', #33, 0.1);
#33 = DIRECTION('', (0., 0., 1.));
#14 = AXIS2_PLACEMENT_3D('', #34, #33, #36);
#15 = AXIS2_PLACEMENT_3D('', #35, #33, #36);
#34 = CARTESIAN_POINT('', (0., 0., 0.));
#35 = CARTESIAN_POINT('', (0., 0., 0.1));
#36 = DIRECTION('', (1., 0., 0.));
ENDSEC;
END-ISO-10303-21;"#;
        let table = Table::from_step(step).unwrap();
        let shell = table
            .to_compressed_shell(table.shell.values().next().unwrap())
            .unwrap();
        let tol =
            tessellation_tolerance(&shell.vertices, shell.edges.iter().map(|edge| &edge.curve));
        let vertex_tol = tessellation_tolerance(&shell.vertices, std::iter::empty());
        assert!(
            vertex_tol < tol * 0.1,
            "vertices already captured the curved extent"
        );
        assert!(
            tol > 0.09,
            "curved extent not reflected in tolerance: {tol}"
        );
        let mesh = parse(step, mesh::PREVIEW_TRIANGLES);
        assert!(matches!(mesh.triangle_count, TriangleCount::Exact(n) if n < 2000));
        assert!(
            mesh.extents[0] > 18.0 && mesh.extents[1] > 18.0,
            "{:?}",
            mesh.extents
        );
    }
}
