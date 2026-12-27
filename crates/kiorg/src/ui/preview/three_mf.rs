//! 3MF file loader that produces a [`MeshMeta`] for the shared mesh preview.
//!
//! Handles production-extension `p:path` split models and Bambu Studio projects.
//! Decompressed entries are limited to 64 MiB each and 128 MiB per preview.

use std::io::{Cursor, Read, Seek};
use std::sync::Arc;

use glam::{DMat4, DVec3};
use lib3mf_core::archive::{ArchiveReader, find_model_path};
use lib3mf_core::error::{Lib3mfError, Result as ThreeMfResult};
use lib3mf_core::model::resolver::PartResolver;
use lib3mf_core::model::{
    Color, Geometry, Mesh, Model, Object, ObjectType, ResourceId, Triangle, Unit,
};
use lib3mf_core::parser::parse_model;

use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{MeshMeta, TriangleCount};
use crate::ui::preview::loading::MeshCancellation;
use crate::ui::preview::mesh::{self, MeshAccumulator};

// Same path normalization and depth limit as `PartResolver::resolve_meshes`.
const ROOT_PATH: &str = "ROOT";
const MAIN_MODEL_PART: &str = "3D/3dmodel.model";
const MAX_COMPONENT_DEPTH: u32 = 16;
const MAX_COMPONENT_VISITS: usize = 100_000;
const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

struct BoundedArchive<'a, R> {
    archive: zip::ZipArchive<R>,
    remaining: u64,
    max_entry: u64,
    cancel: &'a MeshCancellation,
}

impl<'a, R: Read + Seek> BoundedArchive<'a, R> {
    fn new(
        mut reader: R,
        max_package: u64,
        max_entry: u64,
        max_total: u64,
        cancel: &'a MeshCancellation,
    ) -> ThreeMfResult<Self> {
        let package_len = reader.seek(std::io::SeekFrom::End(0))?;
        if package_len > max_package {
            return Err(Lib3mfError::Io(std::io::Error::other(format!(
                "3MF preview disabled for packages larger than {max_package} bytes"
            ))));
        }
        reader.seek(std::io::SeekFrom::Start(0))?;
        Ok(Self {
            archive: zip::ZipArchive::new(reader).map_err(|e| Lib3mfError::Io(e.into()))?,
            remaining: max_total,
            max_entry,
            cancel,
        })
    }
}

impl<R: Read + Seek> Read for BoundedArchive<'_, R> {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("archive is not a byte stream"))
    }
}

impl<R: Read + Seek> Seek for BoundedArchive<'_, R> {
    fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::other("archive is not seekable"))
    }
}

impl<R: Read + Seek> ArchiveReader for BoundedArchive<'_, R> {
    fn read_entry(&mut self, name: &str) -> ThreeMfResult<Vec<u8>> {
        let name = name.trim_start_matches('/');
        let mut file = self.archive.by_name(name).map_err(|e| match e {
            zip::result::ZipError::FileNotFound => {
                Lib3mfError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, e))
            }
            _ => Lib3mfError::Io(std::io::Error::other(e)),
        })?;
        let limit = self.max_entry.min(self.remaining);
        let Some(bytes) = self.cancel.read_bounded(file.by_ref(), limit)? else {
            self.remaining = 0;
            return Err(Lib3mfError::Io(std::io::Error::other(format!(
                "3MF preview disabled: decompressed size limit exceeded for {name}"
            ))));
        };
        self.remaining -= bytes.len() as u64;
        Ok(bytes)
    }

    fn entry_exists(&mut self, name: &str) -> bool {
        self.archive.by_name(name.trim_start_matches('/')).is_ok()
    }

    fn list_entries(&mut self) -> ThreeMfResult<Vec<String>> {
        self.archive
            .file_names()
            .map(|name| {
                name.map(|name| name.into_owned())
                    .map_err(|e| Lib3mfError::Io(std::io::Error::other(e)))
            })
            .collect()
    }
}

/// Load a 3MF package into mesh preview metadata.
pub fn load(entry: DirEntryMeta, cancel: &MeshCancellation) -> Result<MeshMeta, String> {
    cancel.check()?;
    let (title, file_id) = mesh::identity(&entry);
    let file =
        std::fs::File::open(&entry.path).map_err(|e| format!("failed to open 3MF file: {e}"))?;
    // A 3MF package is a ZIP. Its size is not 50 B/tri, so the STL high cap
    // would reserve hundreds of megabytes for thumbnails and project settings.
    parse_3mf(file, title, file_id, mesh::PREVIEW_TRIANGLES, cancel)
}

fn parse_3mf<R: Read + Seek>(
    reader: R,
    title: String,
    file_id: Arc<str>,
    cap: usize,
    cancel: &MeshCancellation,
) -> Result<MeshMeta, String> {
    let mut archiver = BoundedArchive::new(
        reader,
        MAX_PACKAGE_BYTES,
        MAX_ENTRY_BYTES,
        MAX_TOTAL_BYTES,
        cancel,
    )
    .map_err(|e| format!("failed to open 3MF package: {e}"))?;
    let model_path =
        find_model_path(&mut archiver).map_err(|e| format!("failed to locate 3MF model: {e}"))?;
    let model_data = archiver
        .read_entry(&model_path)
        .map_err(|e| format!("failed to read {model_path}: {e}"))?;
    let model =
        parse_model(Cursor::new(model_data)).map_err(|e| format!("failed to parse 3MF: {e}"))?;
    cancel.check()?;

    let bambu = is_bambu_model(&model) || archiver.entry_exists("Metadata/project_settings.config");
    let root_unit = model.unit;

    // `resolve_meshes` drops each object's property id and the part that owns
    // it, so a `p:path` file would look up materials in the root model.
    let mut resolver = PartResolver::new(&mut archiver, model);
    let mut acc = MeshAccumulator::with_cap(cap);
    let triangle_count = collect_build(&mut resolver, root_unit, &mut acc, cancel)?;

    let format = if bambu { "3MF (Bambu)" } else { "3MF" };
    let mut meta = acc.finish(title, file_id, format, triangle_count)?;
    meta.unit = Some(unit_label(root_unit));
    Ok(meta)
}

fn unit_label(unit: Unit) -> &'static str {
    match unit {
        Unit::Micron => "µm",
        Unit::Millimeter => "mm",
        Unit::Centimeter => "cm",
        Unit::Inch => "in",
        Unit::Foot => "ft",
        Unit::Meter => "m",
    }
}

fn collect_build<A: ArchiveReader>(
    resolver: &mut PartResolver<'_, A>,
    root_unit: Unit,
    acc: &mut MeshAccumulator,
    cancel: &MeshCancellation,
) -> Result<TriangleCount, String> {
    collect_build_with_budget(resolver, root_unit, acc, MAX_COMPONENT_VISITS, cancel)
}

fn collect_build_with_budget<A: ArchiveReader>(
    resolver: &mut PartResolver<'_, A>,
    root_unit: Unit,
    acc: &mut MeshAccumulator,
    budget: usize,
    cancel: &MeshCancellation,
) -> Result<TriangleCount, String> {
    let build_items = resolver.get_root_model().build.items.clone();
    let mut walker = Walker {
        resolver,
        acc,
        ancestry: Vec::new(),
        remaining_visits: budget,
        exhausted: false,
        origin: None,
        cancel,
    };
    let mut count = 0usize;
    for item in &build_items {
        if item.printable == Some(false) {
            continue;
        }
        if walker.remaining_visits == 0 {
            walker.exhausted = true;
            break;
        }
        count = count.saturating_add(walker.walk(
            item.object_id,
            item.path.as_deref(),
            item.transform.as_dmat4(),
            root_unit,
            0,
        )?);
        if walker.exhausted {
            break;
        }
    }
    Ok(if walker.exhausted {
        // Counts from meshes visited after the preview filled may include
        // invalid triangles. `finish` raises this bound to the emitted count.
        TriangleCount::AtLeast(0)
    } else {
        TriangleCount::Exact(count)
    })
}

/// Depth-first walk over build items and component trees.
struct Walker<'r, 'a, 'c, A: ArchiveReader> {
    resolver: &'r mut PartResolver<'a, A>,
    acc: &'r mut MeshAccumulator,
    /// `(object id, canonical part path)` chain for cycle detection.
    ancestry: Vec<(u32, String)>,
    remaining_visits: usize,
    exhausted: bool,
    origin: Option<DVec3>,
    cancel: &'c MeshCancellation,
}

impl<A: ArchiveReader> Walker<'_, '_, '_, A> {
    /// Emit `id` and its descendants. `transform` maps the object's part into
    /// root-model coordinates, expressed in `parent_unit`.
    fn walk(
        &mut self,
        id: ResourceId,
        path: Option<&str>,
        transform: DMat4,
        parent_unit: Unit,
        depth: u32,
    ) -> Result<usize, String> {
        self.cancel.check()?;
        self.remaining_visits -= 1;
        if depth > MAX_COMPONENT_DEPTH {
            return Err(format!(
                "failed to resolve 3MF meshes: component tree depth {depth} exceeds maximum of {MAX_COMPONENT_DEPTH}"
            ));
        }

        // Instancing is legal. Only the current chain is a cycle.
        let canonical = canonical_path(path);
        let key = (id.0, canonical.clone());
        if self.ancestry.contains(&key) {
            return Err(format!(
                "failed to resolve 3MF meshes: cycle detected for object {} in {canonical}",
                id.0
            ));
        }
        self.ancestry.push(key);

        let (mut count, children) = {
            let resolved = self
                .resolver
                .resolve_object(id, path)
                .map_err(|e| format!("failed to resolve 3MF meshes: {e}"))?;
            let Some((model, object)) = resolved else {
                return Err(format!(
                    "failed to resolve 3MF meshes: object {} not found in {canonical}",
                    id.0
                ));
            };
            // Convert this part's units into the parent's before its transform.
            let transform = if model.unit == parent_unit {
                transform
            } else {
                let unit_scale = model.unit.scale_factor() / parent_unit.scale_factor();
                transform * DMat4::from_scale(DVec3::splat(unit_scale))
            };
            match &object.geometry {
                Geometry::Mesh(mesh) if object.object_type != ObjectType::Other => {
                    emit_mesh(
                        model,
                        object,
                        mesh,
                        transform,
                        self.acc,
                        &mut self.origin,
                        self.cancel,
                    )?;
                    (mesh.triangles.len(), None)
                }
                Geometry::Components(comps) => {
                    // The root model does not inherit its path. An object in a
                    // sub-file does, so a child without its own `p:path` stays there.
                    let inherited_path = (canonical != ROOT_PATH).then_some(canonical.clone());
                    let children = (
                        comps.components.len(),
                        inherited_path,
                        transform,
                        model.unit,
                    );
                    (0, Some(children))
                }
                _ => (0, None),
            }
        };

        if let Some((component_count, inherited_path, transform, unit)) = children {
            for index in 0..component_count {
                if self.remaining_visits == 0 {
                    self.exhausted = true;
                    break;
                }
                // Reborrow the parent for one component at a time; a child
                // resolution needs mutable access to the same resolver.
                let (_, object) = self
                    .resolver
                    .resolve_object(id, path)
                    .map_err(|e| format!("failed to resolve 3MF meshes: {e}"))?
                    .ok_or_else(|| {
                        format!(
                            "failed to resolve 3MF meshes: object {} not found in {canonical}",
                            id.0
                        )
                    })?;
                let Geometry::Components(components) = &object.geometry else {
                    return Err(format!(
                        "failed to resolve 3MF meshes: object {} changed geometry",
                        id.0
                    ));
                };
                let comp = components.components[index].clone();
                let next_path = comp.path.as_deref().or(inherited_path.as_deref());
                count = count.saturating_add(self.walk(
                    comp.object_id,
                    next_path,
                    transform * comp.transform.as_dmat4(),
                    unit,
                    depth + 1,
                )?);
                if self.exhausted {
                    break;
                }
            }
        }

        self.ancestry.pop();
        Ok(count)
    }
}

fn canonical_path(path: Option<&str>) -> String {
    match path {
        None | Some(ROOT_PATH) => ROOT_PATH.to_string(),
        Some(path) => {
            let path = path.trim_start_matches('/');
            if path.is_empty() || path.eq_ignore_ascii_case(MAIN_MODEL_PART) {
                ROOT_PATH.to_string()
            } else {
                path.to_string()
            }
        }
    }
}

fn is_bambu_model(model: &Model) -> bool {
    model.extra_namespaces.contains_key("BambuStudio")
        || model
            .metadata
            .get("Application")
            .is_some_and(|value| value.contains("Bambu"))
}

fn emit_mesh(
    model: &Model,
    object: &Object,
    mesh: &Mesh,
    transform: DMat4,
    acc: &mut MeshAccumulator,
    origin: &mut Option<DVec3>,
    cancel: &MeshCancellation,
) -> Result<(), String> {
    if acc.is_full() {
        return Ok(());
    }
    acc.reserve_triangles(mesh.triangles.len());
    // Pre-transform vertices once for dense meshes where vertices are shared across
    // triangles; for sparse or cap-bounded meshes, transform referenced corners on demand.
    let max_emitted = mesh.triangles.len().min(acc.remaining_triangles());
    if mesh.vertices.len() <= max_emitted.saturating_mul(3) {
        let mut buf = Vec::with_capacity(mesh.vertices.len());
        for (index, p) in mesh.vertices.iter().enumerate() {
            if index.is_multiple_of(4096) {
                cancel.check()?;
            }
            buf.push(transform.transform_point3(DVec3::new(p.x.into(), p.y.into(), p.z.into())));
        }
        emit_triangles(model, object, mesh, acc, origin, cancel, |index| {
            buf.get(index as usize).copied()
        })
    } else {
        emit_triangles(model, object, mesh, acc, origin, cancel, |index| {
            mesh.vertices
                .get(index as usize)
                .map(|p| transform.transform_point3(DVec3::new(p.x.into(), p.y.into(), p.z.into())))
        })
    }
}

fn emit_triangles(
    model: &Model,
    object: &Object,
    mesh: &Mesh,
    acc: &mut MeshAccumulator,
    origin: &mut Option<DVec3>,
    cancel: &MeshCancellation,
    corner: impl Fn(u32) -> Option<DVec3>,
) -> Result<(), String> {
    let default_color = object
        .pid
        .map(|pid| lookup_color(model, pid, object.pindex.unwrap_or(0)))
        .unwrap_or(mesh::DEFAULT_MESH_COLOR);
    for (index, tri) in mesh.triangles.iter().enumerate() {
        if index.is_multiple_of(1024) {
            cancel.check()?;
        }
        if acc.is_full() {
            return Ok(());
        }
        let (Some(v0), Some(v1), Some(v2)) = (corner(tri.v1), corner(tri.v2), corner(tri.v3))
        else {
            acc.skip_triangle();
            continue;
        };
        if [v0, v1, v2].iter().any(|v| !v.is_finite()) {
            acc.skip_triangle();
            continue;
        }
        let reference = *origin.get_or_insert(v0);
        let [v0, v1, v2] = [v0, v1, v2].map(|v| (v - reference).as_vec3().to_array());
        let has_own_properties =
            tri.pid.is_some() || tri.p1.is_some() || tri.p2.is_some() || tri.p3.is_some();
        let colors = if has_own_properties {
            triangle_colors(model, object.pid, object.pindex, tri)
        } else {
            [default_color; 3]
        };
        acc.push_triangle_colors(None, v0, v1, v2, colors);
    }
    Ok(())
}

/// Group is the triangle `pid`, else the object's. Per the 3MF Core Spec,
/// `object_pindex` only applies when referencing the object's own group; a
/// triangle naming a different `pid` without `p1` defaults to index 0.
/// `p2` and `p3` fall back to `i0`, so a lone `p1` paints every corner.
fn triangle_colors(
    model: &Model,
    object_pid: Option<ResourceId>,
    object_pindex: Option<u32>,
    tri: &Triangle,
) -> [[u8; 4]; 3] {
    let tri_pid = tri.pid.map(ResourceId);
    let Some(group) = tri_pid.or(object_pid) else {
        return [mesh::DEFAULT_MESH_COLOR; 3];
    };
    let inherited_pindex = if tri_pid.is_none() || tri_pid == object_pid {
        object_pindex
    } else {
        None
    };
    let i0 = tri.p1.or(inherited_pindex).unwrap_or(0);
    let i1 = tri.p2.unwrap_or(i0);
    let i2 = tri.p3.unwrap_or(i0);
    [
        lookup_color(model, group, i0),
        lookup_color(model, group, i1),
        lookup_color(model, group, i2),
    ]
}

fn lookup_color(model: &Model, id: ResourceId, index: u32) -> [u8; 4] {
    let index = index as usize;
    // Texture, composite, and multi-property groups are not display colors.
    if let Some(group) = model.resources.get_base_materials(id) {
        return group
            .materials
            .get(index)
            .map(|material| rgba(material.display_color))
            .unwrap_or(mesh::DEFAULT_MESH_COLOR);
    }
    if let Some(group) = model.resources.get_color_group(id) {
        return group
            .colors
            .get(index)
            .copied()
            .map(rgba)
            .unwrap_or(mesh::DEFAULT_MESH_COLOR);
    }
    mesh::DEFAULT_MESH_COLOR
}

fn rgba(color: Color) -> [u8; 4] {
    [color.r, color.g, color.b, 255]
}

#[cfg(any(test, feature = "testing"))]
const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>
</Types>"#;

#[cfg(any(test, feature = "testing"))]
const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>
</Relationships>"#;

#[cfg(any(test, feature = "testing"))]
const SIMPLE_TRIANGLE_MODEL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <resources>
    <object id="1">
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0"/>
          <vertex x="2" y="0" z="0"/>
          <vertex x="0" y="3" z="0"/>
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2"/>
        </triangles>
      </mesh>
    </object>
  </resources>
  <build>
    <item objectid="1"/>
  </build>
</model>"#;

/// Write a 3MF ZIP package from `(entry name, XML)` parts.
#[cfg(any(test, feature = "testing"))]
pub fn write_3mf_package<W: std::io::Write + Seek>(
    writer: W,
    parts: &[(&str, &str)],
) -> zip::result::ZipResult<W> {
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    let mut zip = ZipWriter::new(writer);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o644);
    for (name, content) in parts {
        zip.start_file(*name, options)?;
        zip.write_all(content.as_bytes())?;
    }
    zip.finish()
}

/// One-triangle 3MF used by unit and UI tests.
#[cfg(any(test, feature = "testing"))]
pub fn write_simple_triangle_3mf<W: std::io::Write + Seek>(writer: W) -> zip::result::ZipResult<W> {
    write_3mf_package(
        writer,
        &[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/3dmodel.model", SIMPLE_TRIANGLE_MODEL),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lib3mf_core::archive::ZipArchiver;

    fn parse_parts(parts: &[(&str, &str)]) -> MeshMeta {
        let mut buf = Cursor::new(Vec::new());
        buf = write_3mf_package(buf, parts).unwrap();
        buf.set_position(0);
        parse_3mf(
            buf,
            "t.3mf".into(),
            Arc::from("t.3mf"),
            crate::ui::preview::mesh::PREVIEW_TRIANGLES,
            &MeshCancellation::default(),
        )
        .unwrap()
    }

    fn parse_root_model(model: &str) -> MeshMeta {
        parse_parts(&[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/3dmodel.model", model),
        ])
    }

    #[test]
    fn parse_written_triangle() {
        let mesh = parse_root_model(SIMPLE_TRIANGLE_MODEL);
        assert_eq!(mesh.format, "3MF");
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_eq!(mesh.vertices.len(), 3);
        assert_flat(&mesh, 0, mesh::DEFAULT_MESH_COLOR);
        assert!((mesh.extents[0] - 2.0).abs() < 1e-4);
        assert!((mesh.extents[1] - 3.0).abs() < 1e-4);
    }

    #[test]
    fn translated_components_keep_small_geometry() {
        let model = SIMPLE_TRIANGLE_MODEL
            .replace(
                "</resources>",
                r#"<object id="2"><components><component objectid="1" transform="1 0 0 0 1 0 0 0 1 1 0 0"/></components></object></resources>"#,
            )
            .replace(
                r#"<item objectid="1"/>"#,
                r#"<item objectid="2" transform="1 0 0 0 1 0 0 0 1 100000000 100000000 0"/>"#,
            );
        let mesh = parse_root_model(&model);
        assert!((mesh.extents[0] - 2.0).abs() < 1e-6);
        assert!((mesh.extents[1] - 3.0).abs() < 1e-6);
        assert!(
            mesh.vertices
                .iter()
                .all(|v| v.position.iter().all(|x| x.is_finite()))
        );
        assert_ne!(mesh.vertices[0].position, mesh.vertices[1].position);
    }

    #[test]
    fn archive_limits_entry_and_total_decompressed_bytes() {
        let cancel = MeshCancellation::default();
        let pkg = write_3mf_package(
            Cursor::new(Vec::new()),
            &[
                ("root.model", SIMPLE_TRIANGLE_MODEL),
                ("child.model", SIMPLE_TRIANGLE_MODEL),
            ],
        )
        .unwrap();
        let size = SIMPLE_TRIANGLE_MODEL.len() as u64;

        // Package size limit before opening ZIP central directory
        let pkg_len = pkg.get_ref().len() as u64;
        assert!(
            BoundedArchive::new(
                Cursor::new(pkg.get_ref().clone()),
                pkg_len - 1,
                size * 2,
                size * 2,
                &cancel,
            )
            .is_err()
        );

        // Per-entry limit
        let mut archive = BoundedArchive::new(
            Cursor::new(pkg.get_ref().clone()),
            MAX_PACKAGE_BYTES,
            size - 1,
            size * 2,
            &cancel,
        )
        .unwrap();
        assert!(
            archive
                .read_entry("root.model")
                .unwrap_err()
                .to_string()
                .contains("decompressed size limit")
        );

        // Cumulative limit across PartResolver
        let mut archive = BoundedArchive::new(
            Cursor::new(pkg.into_inner()),
            MAX_PACKAGE_BYTES,
            size,
            size * 2 - 1,
            &cancel,
        )
        .unwrap();
        let root = parse_model(Cursor::new(archive.read_entry("root.model").unwrap())).unwrap();
        let mut resolver = PartResolver::new(&mut archive, root);
        assert!(
            resolver
                .resolve_object(ResourceId(1), Some("child.model"))
                .unwrap_err()
                .to_string()
                .contains("decompressed size limit")
        );
    }

    #[test]
    fn parse_trailing_metadata() {
        let model = SIMPLE_TRIANGLE_MODEL.replace(
            "</model>",
            "<metadata name=\"CopyRight\">[]</metadata></model>",
        );
        let mesh = parse_root_model(&model);
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
    }

    #[test]
    fn parse_production_path() {
        let root = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06" requiredextensions="p">
  <resources>
    <object id="11" p:UUID="00000004-61cb-4c03-9d28-80fed5dfa1dc" type="model">
      <components>
        <component p:path="/3D/Objects/object_4.model" objectid="1" transform="2 0 0 0 2 0 0 0 2 10 0 0"/>
      </components>
    </object>
  </resources>
  <build>
    <item objectid="11"/>
  </build>
<metadata name="CopyRight">[]</metadata>
</model>"#;
        let child = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <resources>
    <object id="1">
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0"/>
          <vertex x="1" y="0" z="0"/>
          <vertex x="0" y="1" z="0"/>
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2"/>
        </triangles>
      </mesh>
    </object>
  </resources>
  <build/>
</model>"#;
        let child_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Target="/3D/Objects/object_4.model" Id="rel-1" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>
</Relationships>"#;
        let mesh = parse_parts(&[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/_rels/3dmodel.model.rels", child_rels),
            ("3D/3dmodel.model", root),
            ("3D/Objects/object_4.model", child),
        ]);
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert!((mesh.extents[0] - 2.0).abs() < 1e-4);
        assert!((mesh.extents[1] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn parse_bambu_namespace() {
        let model = SIMPLE_TRIANGLE_MODEL.replace(
            "xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">",
            "xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\" xmlns:BambuStudio=\"http://schemas.bambulab.com/package/2021\">\n <metadata name=\"Application\">BambuStudio-02.04.00.70</metadata>",
        );
        let mesh = parse_parts(&[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/3dmodel.model", &model),
            (
                "Metadata/project_settings.config",
                r#"{"from_prusa_slicer":"0"}"#,
            ),
        ]);
        assert_eq!(mesh.format, "3MF (Bambu)");
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    fn corner_color(mesh: &MeshMeta, triangle: usize, corner: usize) -> [u8; 4] {
        mesh.vertices[triangle * 3 + corner].color
    }

    fn assert_flat(mesh: &MeshMeta, triangle: usize, color: [u8; 4]) {
        for corner in 0..3 {
            assert_eq!(corner_color(mesh, triangle, corner), color);
        }
    }

    fn model_xml(resources: &str, build: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <resources>
{resources}
  </resources>
  <build>
{build}
  </build>
</model>"#
        )
    }

    fn mesh_object(id: u32, attrs: &str, triangle_attrs: &str) -> String {
        let attrs = if attrs.is_empty() {
            String::new()
        } else {
            format!(" {attrs}")
        };
        let triangle_attrs = if triangle_attrs.is_empty() {
            String::new()
        } else {
            format!(" {triangle_attrs}")
        };
        format!(
            r#"    <object id="{id}"{attrs}>
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0"/>
          <vertex x="1" y="0" z="0"/>
          <vertex x="0" y="1" z="0"/>
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2"{triangle_attrs}/>
        </triangles>
      </mesh>
    </object>"#
        )
    }

    fn two_colors() -> &'static str {
        r##"    <basematerials id="1">
      <base name="red" displaycolor="#FF0000"/>
      <base name="green" displaycolor="#00FF00"/>
    </basematerials>"##
    }

    #[test]
    fn object_material_colors_each_build_item() {
        let model = model_xml(
            &format!(
                "{}\n{}\n{}",
                two_colors(),
                mesh_object(2, r#"pid="1" pindex="0""#, ""),
                mesh_object(3, r#"pid="1" pindex="1""#, ""),
            ),
            "    <item objectid=\"2\"/>\n    <item objectid=\"3\"/>",
        );
        let mesh = parse_root_model(&model);
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(2));
        assert_eq!(mesh.vertices.len(), 6);
        assert_flat(&mesh, 0, RED);
        assert_flat(&mesh, 1, GREEN);
    }

    #[test]
    fn triangle_p1_overrides_object_pindex_for_every_corner() {
        let model = model_xml(
            &format!(
                "{}\n{}\n{}",
                two_colors(),
                mesh_object(2, r#"pid="1" pindex="0""#, r#"p1="1""#),
                mesh_object(3, r#"pid="1" pindex="1""#, r#"pid="1""#),
            ),
            "    <item objectid=\"2\"/>\n    <item objectid=\"3\"/>",
        );
        let mesh = parse_root_model(&model);
        // Lone p1 paints all three corners. A triangle pid matching the object
        // pid with no p1 still uses the object pindex, not property 0.
        assert_flat(&mesh, 0, GREEN);
        assert_flat(&mesh, 1, GREEN);
    }

    #[test]
    fn triangle_different_pid_without_p1_does_not_reuse_object_pindex() {
        let resources = format!(
            r##"{}
    <basematerials id="2">
      <base name="blue" displaycolor="#0000FF"/>
      <base name="red" displaycolor="#FF0000"/>
    </basematerials>
{}"##,
            two_colors(),
            mesh_object(3, r#"pid="1" pindex="1""#, r#"pid="2""#),
        );
        let mesh = parse_root_model(&model_xml(&resources, "    <item objectid=\"3\"/>"));
        // Triangle overrides pid to 2 without p1, so it defaults to index 0 (BLUE),
        // not object pindex 1 (RED).
        assert_flat(&mesh, 0, BLUE);
    }

    #[test]
    fn triangle_corners_keep_distinct_colors() {
        let materials = r##"    <basematerials id="1">
      <base name="red" displaycolor="#FF0000"/>
      <base name="green" displaycolor="#00FF00"/>
      <base name="blue" displaycolor="#0000FF"/>
    </basematerials>"##;
        let model = model_xml(
            &format!(
                "{materials}\n{}",
                mesh_object(2, r#"pid="1" pindex="0""#, r#"p1="0" p2="1" p3="2""#)
            ),
            "    <item objectid=\"2\"/>",
        );
        let mesh = parse_root_model(&model);
        assert_eq!(corner_color(&mesh, 0, 0), RED);
        assert_eq!(corner_color(&mesh, 0, 1), GREEN);
        assert_eq!(corner_color(&mesh, 0, 2), BLUE);
    }

    #[test]
    fn colorgroup_ignores_alpha() {
        let resources = format!(
            r##"    <colorgroup id="1">
      <color color="#00FF0080"/>
    </colorgroup>
{}"##,
            mesh_object(2, r#"pid="1" pindex="0""#, "")
        );
        let mesh = parse_root_model(&model_xml(&resources, "    <item objectid=\"2\"/>"));
        assert_flat(&mesh, 0, GREEN);
    }

    #[test]
    fn component_child_uses_its_own_material() {
        let resources = format!(
            "{}\n{}\n    <object id=\"3\">\n      <components>\n        <component objectid=\"2\"/>\n      </components>\n    </object>",
            two_colors(),
            mesh_object(2, r#"pid="1" pindex="1""#, "")
        );
        let mesh = parse_root_model(&model_xml(&resources, "    <item objectid=\"3\"/>"));
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_flat(&mesh, 0, GREEN);
    }

    #[test]
    fn production_part_color_ignores_root_material_with_the_same_id() {
        let root = r##"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06" requiredextensions="p">
  <resources>
    <basematerials id="1">
      <base name="root-red" displaycolor="#FF0000"/>
    </basematerials>
    <object id="11" type="model">
      <components>
        <component p:path="/3D/Objects/object_4.model" objectid="2" transform="2 0 0 0 2 0 0 0 2 10 0 0"/>
      </components>
    </object>
  </resources>
  <build>
    <item objectid="11"/>
  </build>
</model>"##;
        let child = r##"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <resources>
    <basematerials id="1">
      <base name="part-green" displaycolor="#00FF00"/>
    </basematerials>
    <object id="2" pid="1" pindex="0">
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0"/>
          <vertex x="1" y="0" z="0"/>
          <vertex x="0" y="1" z="0"/>
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2"/>
        </triangles>
      </mesh>
    </object>
  </resources>
  <build/>
</model>"##;
        let child_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Target="/3D/Objects/object_4.model" Id="rel-1" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>
</Relationships>"#;
        let mesh = parse_parts(&[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/_rels/3dmodel.model.rels", child_rels),
            ("3D/3dmodel.model", root),
            ("3D/Objects/object_4.model", child),
        ]);
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_flat(&mesh, 0, GREEN);
        assert!((mesh.extents[0] - 2.0).abs() < 1e-4);
        assert!((mesh.extents[1] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn sub_model_unit_scales_into_root_unit() {
        let root = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06">
  <resources/>
  <build>
    <item objectid="2" p:path="/3D/Objects/inch_part.model"/>
  </build>
</model>"#;
        let child = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="inch" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <resources>
    <object id="2">
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0"/>
          <vertex x="1" y="0" z="0"/>
          <vertex x="0" y="2" z="0"/>
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2"/>
        </triangles>
      </mesh>
    </object>
  </resources>
  <build/>
</model>"#;
        let mesh = parse_parts(&[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/3dmodel.model", root),
            ("3D/Objects/inch_part.model", child),
        ]);
        assert!((mesh.extents[0] - 25.4).abs() < 1e-3);
        assert!((mesh.extents[1] - 50.8).abs() < 1e-3);
        assert_eq!(
            mesh.unit,
            Some("mm"),
            "extents are in the root model's unit"
        );
    }

    #[test]
    fn build_item_path_uses_that_parts_materials() {
        let root = r##"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06">
  <resources>
    <basematerials id="1">
      <base name="root-red" displaycolor="#FF0000"/>
    </basematerials>
  </resources>
  <build>
    <item objectid="2" p:path="/3D/Objects/object_4.model"/>
  </build>
</model>"##;
        let child = r##"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
  <resources>
    <basematerials id="1">
      <base name="part-blue" displaycolor="#0000FF"/>
    </basematerials>
    <object id="2" pid="1" pindex="0">
      <mesh>
        <vertices>
          <vertex x="0" y="0" z="0"/>
          <vertex x="1" y="0" z="0"/>
          <vertex x="0" y="1" z="0"/>
        </vertices>
        <triangles>
          <triangle v1="0" v2="1" v3="2"/>
        </triangles>
      </mesh>
    </object>
  </resources>
  <build/>
</model>"##;
        let mesh = parse_parts(&[
            ("[Content_Types].xml", CONTENT_TYPES),
            ("_rels/.rels", RELS),
            ("3D/3dmodel.model", root),
            ("3D/Objects/object_4.model", child),
        ]);
        assert_flat(&mesh, 0, BLUE);
    }

    #[test]
    fn unknown_properties_stay_default_blue() {
        let resources = format!(
            r##"    <basematerials id="3">
      <base name="red" displaycolor="#FF0000"/>
    </basematerials>
    <texture2d id="1" path="/3D/tex.png" contenttype="image/png"/>
    <texture2dgroup id="2" texid="1">
      <tex2coord u="0" v="0"/>
    </texture2dgroup>
{}
{}
{}"##,
            mesh_object(4, r#"pid="2" pindex="0""#, ""),
            mesh_object(5, r#"pid="99" pindex="0""#, ""),
            mesh_object(6, r#"pid="3" pindex="4""#, ""),
        );
        let mesh = parse_root_model(&model_xml(
            &resources,
            "    <item objectid=\"4\"/>\n    <item objectid=\"5\"/>\n    <item objectid=\"6\"/>",
        ));
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(3));
        assert_flat(&mesh, 0, mesh::DEFAULT_MESH_COLOR);
        assert_flat(&mesh, 1, mesh::DEFAULT_MESH_COLOR);
        assert_flat(&mesh, 2, mesh::DEFAULT_MESH_COLOR);
    }

    #[test]
    fn skips_non_printable_items_and_other_meshes_but_walks_other_components() {
        let resources = format!(
            "{}\n{}\n{}\n    <object id=\"4\" type=\"other\">\n      <components>\n        <component objectid=\"2\"/>\n        <component objectid=\"3\"/>\n      </components>\n    </object>",
            two_colors(),
            mesh_object(2, r#"pid="1" pindex="0""#, ""),
            mesh_object(3, r#"type="other" pid="1" pindex="1""#, ""),
        );
        let mesh = parse_root_model(&model_xml(
            &resources,
            "    <item objectid=\"4\"/>\n    <item objectid=\"2\" printable=\"0\"/>",
        ));
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_flat(&mesh, 0, RED);
    }

    #[test]
    fn cap_keeps_the_full_triangle_count() {
        let model = model_xml(
            &format!("{}\n{}", mesh_object(1, "", ""), mesh_object(2, "", "")),
            "    <item objectid=\"1\"/>\n    <item objectid=\"2\"/>",
        );
        let mut buf = Cursor::new(Vec::new());
        buf = write_3mf_package(
            buf,
            &[
                ("[Content_Types].xml", CONTENT_TYPES),
                ("_rels/.rels", RELS),
                ("3D/3dmodel.model", &model),
            ],
        )
        .unwrap();
        buf.set_position(0);
        let mesh = parse_3mf(
            buf,
            "t.3mf".into(),
            Arc::from("t.3mf"),
            1,
            &MeshCancellation::default(),
        )
        .unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(2));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert!(mesh.is_truncated());
        assert_eq!(mesh.vertices.len(), 3);
    }

    #[test]
    fn component_visit_budget_returns_lower_bound() {
        let resources = format!(
            "{}\n<object id=\"2\"><components><component objectid=\"1\"/><component objectid=\"1\"/><component objectid=\"1\"/></components></object>",
            mesh_object(1, "", "")
        );
        let model = model_xml(&resources, "<item objectid=\"2\"/>");
        let mut buf = write_3mf_package(
            Cursor::new(Vec::new()),
            &[
                ("[Content_Types].xml", CONTENT_TYPES),
                ("_rels/.rels", RELS),
                ("3D/3dmodel.model", &model),
            ],
        )
        .unwrap();
        buf.set_position(0);
        let mut archive = ZipArchiver::new(buf).unwrap();
        let model = parse_model(Cursor::new(archive.read_entry(MAIN_MODEL_PART).unwrap())).unwrap();
        let unit = model.unit;
        let mut resolver = PartResolver::new(&mut archive, model);
        let mut acc = MeshAccumulator::with_cap(1);
        let count = collect_build_with_budget(
            &mut resolver,
            unit,
            &mut acc,
            3,
            &MeshCancellation::default(),
        )
        .unwrap();
        assert_eq!(count, TriangleCount::AtLeast(0));
        let mesh = acc
            .finish("test", Arc::<str>::from("test"), "3MF", count)
            .unwrap();
        assert_eq!(mesh.displayed_triangles(), 1);
        assert_eq!(mesh.triangle_count, TriangleCount::AtLeast(1));
        assert!(mesh.is_truncated());
    }

    #[test]
    fn repeated_component_instances_are_bounded() {
        let mut resources = mesh_object(1, "", "");
        for id in 2..=17 {
            resources.push_str(&format!(
                "<object id=\"{id}\"><components><component objectid=\"{}\"/><component objectid=\"{}\"/></components></object>",
                id - 1,
                id - 1,
            ));
        }
        let mesh = parse_root_model(&model_xml(&resources, "<item objectid=\"17\"/>"));
        assert!(matches!(mesh.triangle_count, TriangleCount::AtLeast(n) if n > 0 && n < 65_536));
    }

    #[test]
    fn out_of_range_vertex_index_is_not_reported_as_truncation() {
        let model = SIMPLE_TRIANGLE_MODEL.replace(
            r#"<triangle v1="0" v2="1" v3="2"/>"#,
            r#"<triangle v1="0" v2="1" v3="2"/><triangle v1="0" v2="1" v3="9"/>"#,
        );
        let mesh = parse_root_model(&model);
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert!(!mesh.is_truncated());
    }

    #[test]
    fn component_cycle_is_rejected() {
        let resources = r#"    <object id="1">
      <components><component objectid="2"/></components>
    </object>
    <object id="2">
      <components><component objectid="1"/></components>
    </object>"#;
        let err = parse_root_model_err(&model_xml(resources, "    <item objectid=\"1\"/>"));
        assert!(err.contains("cycle"), "{err}");
    }

    fn parse_root_model_err(model: &str) -> String {
        let mut buf = Cursor::new(Vec::new());
        buf = write_3mf_package(
            buf,
            &[
                ("[Content_Types].xml", CONTENT_TYPES),
                ("_rels/.rels", RELS),
                ("3D/3dmodel.model", model),
            ],
        )
        .unwrap();
        buf.set_position(0);
        parse_3mf(
            buf,
            "t.3mf".into(),
            Arc::from("t.3mf"),
            mesh::PREVIEW_TRIANGLES,
            &MeshCancellation::default(),
        )
        .unwrap_err()
    }
}
