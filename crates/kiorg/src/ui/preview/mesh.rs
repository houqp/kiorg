//! Format-agnostic triangle-mesh preview rendered with wgpu.
//!
//! File loaders (STL, 3MF, STEP) feed [`MeshAccumulator`] and the resulting
//! [`MeshMeta`] is drawn by this module.

use std::fmt::Write as _;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use eframe::{
    egui_wgpu::wgpu::util::DeviceExt as _,
    egui_wgpu::{self, wgpu},
};
use egui::RichText;

use glam::{DVec3, Mat3, Quat, Vec3};

use crate::config::colors::AppColors;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{MeshMeta, MeshVertex, TriangleCount, metadata};

/// Default preview triangle cap. 250k tris × 3 verts × 28 B ≈ 21 MB
/// CPU plus 21 MB GPU, which is enough for a ~800×480 preview canvas.
pub const PREVIEW_TRIANGLES: usize = 250_000;
/// Raised cap for large files. 2M tris ≈ 168 MB CPU + 168 MB GPU.
pub const HIGH_CAP_TRIANGLES: usize = 2_000_000;
/// Binary STL is 50 B/tri; 25 MiB ≈ 524k triangles, so the default cap would
/// drop more than half of a first-N slice. Only then spend the high-cap RAM.
/// 3MF packages and STEP text are not 50 B/tri, so they stay on the default cap.
pub const HIGH_CAP_MIN_FILE_BYTES: u64 = 25 * 1024 * 1024;
/// Bounding-sphere radius after normalization, at zoom 1. Stays under 1 so a
/// rotated part remains inside NDC. The shader's depth map assumes this is
/// well below 2 (`0.5 - z * 0.25`).
const FIT_RADIUS: f32 = 0.92;
/// Albedo used when a mesh has no material color. STL and STEP always use this.
pub const DEFAULT_MESH_COLOR: [u8; 4] = [158, 199, 235, 255];
const VERTEX_STRIDE: u64 = std::mem::size_of::<MeshVertex>() as u64;
const UNIFORM_FLOATS: usize = 16;
const UNIFORM_BYTES: u64 = (UNIFORM_FLOATS * std::mem::size_of::<f32>()) as u64;

#[must_use]
pub fn triangle_budget(file_size: u64) -> usize {
    if file_size >= HIGH_CAP_MIN_FILE_BYTES {
        HIGH_CAP_TRIANGLES
    } else {
        PREVIEW_TRIANGLES
    }
}

/// Title (file name) and GPU/camera id (lossless path bytes + mtime).
#[must_use]
pub fn identity(entry: &DirEntryMeta) -> (String, Arc<str>) {
    let title = entry
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mtime = entry
        .modified
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path_bytes = entry.path.as_os_str().as_encoded_bytes();
    let mut file_id = String::with_capacity(path_bytes.len() * 2 + 32);
    for byte in path_bytes {
        let _ = write!(file_id, "{byte:02x}");
    }
    let _ = write!(file_id, ":{mtime}");
    (title, Arc::from(file_id))
}

#[derive(Clone, Copy, PartialEq)]
struct MeshView {
    /// View-space rotation. Incremental drags left-multiply so the mesh
    /// follows the cursor on both axes (screen-space trackball).
    rotation: Quat,
    zoom: f32,
    /// Screen-space offset in NDC, applied after zoom. Y is up.
    pan: egui::Vec2,
}

impl Default for MeshView {
    fn default() -> Self {
        Self {
            rotation: trimetric_rotation(),
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
        }
    }
}

/// CAD trimetric view (the FreeCAD `Std_ViewTrimetric` camera).
///
/// STL, 3MF, and STEP are Z-up. The mesh is rotated by the inverse of that
/// camera, so +Z points up the screen and toward the viewer.
fn trimetric_rotation() -> Quat {
    Quat::from_xyzw(0.446015, 0.119509, 0.229575, 0.856787)
        .normalize()
        .inverse()
}

impl MeshView {
    /// Screen-space drag (egui Y-down) that rotates the mesh with the cursor.
    fn orbit(&mut self, drag: egui::Vec2) {
        self.rotation = (orbit_delta(drag) * self.rotation).normalize();
    }

    /// Alt+right-drag. Horizontal drag yaws around model up; vertical drag
    /// pitches around the camera's right axis. The view is leveled first so
    /// model up is screen-up, and pitch is clamped before the poles so the
    /// turntable never flips upside down.
    fn orbit_turntable(&mut self, drag: egui::Vec2) {
        const SENSITIVITY: f32 = 0.01;
        const MAX_PITCH: f32 = std::f32::consts::FRAC_PI_2 - 1e-3;

        self.level_floor();
        let yaw = Quat::from_rotation_z(-drag.x * SENSITIVITY);
        let after_yaw = (self.rotation * yaw).normalize();

        let up = after_yaw * Vec3::Z;
        let elevation = up.z.atan2(up.y);
        let target = (elevation + drag.y * SENSITIVITY).clamp(-MAX_PITCH, MAX_PITCH);
        let pitch = Quat::from_rotation_x(target - elevation);
        self.rotation = (pitch * after_yaw).normalize();
    }

    /// Drop camera roll so model up lies in the screen's vertical plane.
    fn level_floor(&mut self) {
        let up = self.rotation * Vec3::Z;
        // Top and bottom views leave almost no screen component, and atan2 of
        // that noise is an arbitrary spin.
        if up.x.hypot(up.y) < 1e-3 {
            return;
        }
        let roll = up.x.atan2(up.y);
        if !roll.is_finite() || roll.abs() < 1e-4 {
            return;
        }
        let unroll = Quat::from_rotation_z(roll);
        self.rotation = (unroll * self.rotation).normalize();
    }

    /// Middle-drag or ctrl+right-drag. The model follows the cursor.
    fn pan(&mut self, drag: egui::Vec2, size: egui::Vec2) {
        let width = size.x.max(1.0);
        let height = size.y.max(1.0);
        // egui Y is down; NDC Y is up.
        self.pan.x += drag.x * 2.0 / width;
        self.pan.y -= drag.y * 2.0 / height;
    }

    /// Zoom toward `cursor` in NDC so the point under the pointer stays put.
    fn zoom_by(&mut self, factor: f32, cursor: egui::Vec2) {
        let old = self.zoom;
        self.zoom = (self.zoom * factor).clamp(0.15, 8.0);
        if old.abs() < 1e-6 {
            return;
        }
        let scale = self.zoom / old;
        self.pan = cursor * (1.0 - scale) + self.pan * scale;
    }

    fn uniforms(self, aspect: f32) -> [f32; UNIFORM_FLOATS] {
        let rot = Mat3::from_quat(self.rotation);
        let c0 = rot.col(0);
        let c1 = rot.col(1);
        let c2 = rot.col(2);
        [
            c0.x, c0.y, c0.z, self.zoom, c1.x, c1.y, c1.z, aspect, c2.x, c2.y, c2.z, 0.0,
            self.pan.x, self.pan.y, 0.0, 0.0,
        ]
    }
}

/// Pointer position relative to the view center, in NDC. Y is up.
fn cursor_ndc(pos: egui::Pos2, rect: egui::Rect) -> egui::Vec2 {
    let from_center = pos - rect.center();
    egui::vec2(
        from_center.x * 2.0 / rect.width().max(1.0),
        -from_center.y * 2.0 / rect.height().max(1.0),
    )
}

/// Rotation that moves a point in front of the camera with `drag`.
///
/// egui reports Y-down. View space is X-right, Y-up, Z-toward-camera, so the
/// axis is `(drag.y, drag.x, 0)` — perpendicular to the drag in the screen plane.
fn orbit_delta(drag: egui::Vec2) -> Quat {
    const ORBIT_SENSITIVITY: f32 = 0.01;

    let angle = drag.length() * ORBIT_SENSITIVITY;
    if angle < 1e-8 {
        return Quat::IDENTITY;
    }
    Quat::from_axis_angle(Vec3::new(drag.y, drag.x, 0.0).normalize(), angle)
}

/// Collects triangles from a format loader, then builds a normalized [`MeshMeta`].
pub struct MeshAccumulator {
    vertices: Vec<MeshVertex>,
    min: Vec3,
    max: Vec3,
    pushed: usize,
    /// Triangles the loader counted in its total but could not draw (bad
    /// indices or non-finite coordinates). Subtracted from the total so they
    /// are not reported as cap truncation.
    skipped: usize,
    cap: usize,
}

impl MeshAccumulator {
    #[must_use]
    pub fn with_cap(cap: usize) -> Self {
        Self {
            vertices: Vec::new(),
            min: Vec3::splat(f32::MAX),
            max: Vec3::splat(f32::MIN),
            pushed: 0,
            skipped: 0,
            cap,
        }
    }

    #[must_use]
    pub fn with_triangle_capacity(cap: usize, triangles: usize) -> Self {
        let mut acc = Self::with_cap(cap);
        acc.reserve_triangles(triangles);
        acc
    }

    /// Number of additional triangles accepted before hitting the preview cap.
    #[must_use]
    pub fn remaining_triangles(&self) -> usize {
        self.cap.saturating_sub(self.pushed)
    }

    /// Grow the vertex buffer once for an upcoming mesh. Further pushes up to
    /// this many triangles do not reallocate.
    pub fn reserve_triangles(&mut self, triangles: usize) {
        let room = self.remaining_triangles();
        self.vertices.reserve(triangles.min(room) * 3);
    }

    /// The preview cap is reached; further pushes are ignored. Callers should
    /// still count the file's total triangle count when cheap.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.pushed >= self.cap
    }

    /// Record a triangle that is part of the loader's total but unusable.
    pub fn skip_triangle(&mut self) {
        self.skipped += 1;
    }

    /// Push one triangle in [`DEFAULT_MESH_COLOR`] with an optional shared normal.
    pub fn push_triangle(
        &mut self,
        normal: Option<[f32; 3]>,
        v0: [f32; 3],
        v1: [f32; 3],
        v2: [f32; 3],
    ) {
        self.push_triangle_raw([normal; 3], [v0, v1, v2], [DEFAULT_MESH_COLOR; 3]);
    }

    /// Push one triangle in [`DEFAULT_MESH_COLOR`] with per-corner normals.
    pub fn push_triangle_with_normals(
        &mut self,
        normals: [Option<[f32; 3]>; 3],
        v0: [f32; 3],
        v1: [f32; 3],
        v2: [f32; 3],
    ) {
        self.push_triangle_raw(normals, [v0, v1, v2], [DEFAULT_MESH_COLOR; 3]);
    }

    /// [`push_triangle`](Self::push_triangle) with one albedo per corner.
    /// Equal colors stay flat; different colors are interpolated by the shader.
    pub fn push_triangle_colors(
        &mut self,
        normal: Option<[f32; 3]>,
        v0: [f32; 3],
        v1: [f32; 3],
        v2: [f32; 3],
        colors: [[u8; 4]; 3],
    ) {
        self.push_triangle_raw([normal; 3], [v0, v1, v2], colors);
    }

    fn push_triangle_raw(
        &mut self,
        normals: [Option<[f32; 3]>; 3],
        verts: [[f32; 3]; 3],
        colors: [[u8; 4]; 3],
    ) {
        if self.is_full() {
            return;
        }
        let verts = verts.map(Vec3::from);
        if verts.iter().any(|v| !v.is_finite()) {
            self.skipped += 1;
            return;
        }
        let mut fallback: Option<Vec3> = None;
        for ((v, raw_n), color) in verts.into_iter().zip(normals).zip(colors) {
            self.min = self.min.min(v);
            self.max = self.max.max(v);
            let n = raw_n
                .map(Vec3::from)
                .map(Vec3::as_dvec3)
                // 1e-16 is (1e-8)^2, the shortest normal length treated as usable.
                .filter(|n| n.is_finite() && n.length_squared() > 1e-16)
                .map(|n| n.normalize().as_vec3())
                .unwrap_or_else(|| {
                    *fallback.get_or_insert_with(|| face_normal(verts[0], verts[1], verts[2]))
                });
            self.vertices.push(MeshVertex {
                position: v.to_array(),
                normal: n.to_array(),
                color,
            });
        }
        self.pushed += 1;
    }

    /// Center/scale vertices into view space and produce preview metadata.
    ///
    /// `triangle_count` is the loader's total, including triangles it reported
    /// through [`Self::skip_triangle`] or that were rejected as non-finite.
    pub fn finish(
        mut self,
        title: impl Into<String>,
        file_id: impl Into<Arc<str>>,
        format: impl Into<String>,
        triangle_count: TriangleCount,
    ) -> Result<MeshMeta, String> {
        if self.pushed == 0 {
            return Err("mesh contains no triangles".into());
        }
        let triangle_count = match triangle_count {
            TriangleCount::Exact(total) => {
                TriangleCount::Exact(total.saturating_sub(self.skipped).max(self.pushed))
            }
            TriangleCount::AtLeast(seen) => {
                TriangleCount::AtLeast(seen.saturating_sub(self.skipped).max(self.pushed))
            }
        };
        let min = self.min.as_dvec3();
        let max = self.max.as_dvec3();
        let extents = max - min;
        let center = (min + max) * 0.5;
        let scale = fit_scale(extents);
        for v in &mut self.vertices {
            let p = (Vec3::from(v.position).as_dvec3() - center) * scale;
            v.position = p.as_vec3().to_array();
        }
        Ok(MeshMeta {
            title: title.into(),
            file_id: file_id.into(),
            format: format.into(),
            triangle_count,
            extents: extents.to_array(),
            unit: None,
            vertices: Arc::new(self.vertices),
        })
    }
}

/// Scale the centered AABB so its bounding sphere has radius [`FIT_RADIUS`].
/// Fitting the longest edge leaves a cube's corners outside NDC after the
/// default trimetric rotation.
fn fit_scale(extents: DVec3) -> f64 {
    let radius = extents.length() * 0.5;
    if radius > 0.0 {
        f64::from(FIT_RADIUS) / radius
    } else {
        1.0
    }
}

fn face_normal(v0: Vec3, v1: Vec3, v2: Vec3) -> Vec3 {
    let v0 = v0.as_dvec3();
    let n: DVec3 = (v1.as_dvec3() - v0).cross(v2.as_dvec3() - v0);
    if n.length_squared() > 0.0 {
        n.normalize().as_vec3()
    } else {
        Vec3::Z
    }
}

/// Create GPU pipelines on the egui wgpu renderer. Safe to call when wgpu is
/// unavailable (tests): it becomes a no-op.
pub fn init_wgpu(cc: &eframe::CreationContext<'_>) {
    let Some(render_state) = cc.wgpu_render_state.as_ref() else {
        return;
    };
    let resources = MeshRenderResources::create(&render_state.device, render_state.target_format);
    render_state
        .renderer
        .write()
        .callback_resources
        .insert(resources);
}

pub fn render(
    ui: &mut egui::Ui,
    mesh: &MeshMeta,
    colors: &AppColors,
    _available_width: f32,
    available_height: f32,
) {
    ui.label(
        RichText::new(&mesh.title)
            .color(colors.fg)
            .strong()
            .size(20.0),
    );
    ui.add_space(8.0);

    let canvas_height = (available_height * 0.6).max(180.0);
    // Width outside the frame includes its margin and stroke, so the canvas
    // would be wider than the content area and clip on the right.
    egui::Frame::canvas(ui.style()).show(ui, |ui| {
        let canvas_width = ui.available_width().max(1.0);
        paint_mesh(ui, mesh, egui::vec2(canvas_width, canvas_height), colors);
    });
    ui.label(
        RichText::new(
            "Right-drag to rotate · alt+right-drag keeps the floor · middle-drag or ctrl+right-drag to pan · scroll to zoom · double-click to reset",
        )
        .color(colors.fg_light)
        .small(),
    );
    ui.add_space(12.0);

    ui.label(
        RichText::new("Mesh Metadata")
            .color(colors.fg_folder)
            .strong()
            .size(14.0),
    );
    ui.add_space(5.0);

    let displayed = mesh.displayed_triangles();
    let triangle_label = match mesh.triangle_count {
        TriangleCount::Exact(total) if total <= displayed => total.to_string(),
        TriangleCount::Exact(total) => format!("{total} (showing first {displayed})"),
        TriangleCount::AtLeast(seen) if seen > displayed => {
            format!("{seen}+ (showing first {displayed})")
        }
        TriangleCount::AtLeast(_) => format!("{displayed}+ (capped)"),
    };
    let vertex_label = mesh.vertices.len().to_string();
    let [dx, dy, dz] = mesh.extents;
    let unit = mesh.unit.map(|u| format!(" {u}")).unwrap_or_default();
    let partial = if mesh.is_truncated() {
        " (partial)"
    } else {
        ""
    };
    let bounds = format!("{dx:.3} × {dy:.3} × {dz:.3}{unit}{partial}");

    let rows = [
        (metadata::MESH_FORMAT, mesh.format.as_str()),
        (metadata::MESH_TRIANGLES, triangle_label.as_str()),
        (metadata::MESH_VERTICES, vertex_label.as_str()),
        (metadata::MESH_BOUNDING_BOX, bounds.as_str()),
    ];

    egui::Grid::new("mesh_metadata_grid")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            for (key, value) in rows {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::LEFT), |ui| {
                    ui.set_min_width(super::METADATA_TBL_KEY_COL_W);
                    ui.set_max_width(super::METADATA_TBL_KEY_COL_W);
                    ui.add(egui::Label::new(RichText::new(key).color(colors.fg)).wrap());
                });
                ui.add(egui::Label::new(RichText::new(value).color(colors.fg)).wrap());
                ui.end_row();
            }
        });
}

fn paint_mesh(ui: &mut egui::Ui, mesh: &MeshMeta, size: egui::Vec2, colors: &AppColors) {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());

    let id = ui.id().with("mesh_view").with(&mesh.file_id);
    let mut view = ui
        .ctx()
        .data(|d| d.get_temp::<MeshView>(id).unwrap_or_default());

    // Onshape: right-drag tumbles, alt+right-drag is a turntable, middle-drag
    // and ctrl+right-drag pan. The wheel is the middle button, so a pan does
    // not also zoom.
    let modifiers = ui.input(|i| i.modifiers);
    let right_drag = response.dragged_by(egui::PointerButton::Secondary);
    let middle_drag = response.dragged_by(egui::PointerButton::Middle);
    let panning = middle_drag || (right_drag && modifiers.ctrl);
    if panning {
        view.pan(response.drag_delta(), rect.size());
        ui.ctx().set_cursor_icon(egui::CursorIcon::AllScroll);
    } else if right_drag && modifiers.alt {
        view.orbit_turntable(response.drag_delta());
    } else if right_drag {
        // Screen-space cursor delta (Y-down), not raw device motion whose Y
        // sign differs from pointer movement on macOS.
        view.orbit(response.drag_delta());
    }

    let middle_held = ui.input(|i| i.pointer.middle_down());
    if response.hovered() && !middle_held {
        let mut factor = 1.0_f32;
        let mut consume_scroll = false;
        ui.input(|i| {
            factor *= i.zoom_delta();
            if i.smooth_scroll_delta.y.abs() > 0.0 {
                // Scroll up zooms in, matching Onshape.
                factor *= 1.0 + i.smooth_scroll_delta.y * 0.002;
                consume_scroll = true;
            }
        });
        if consume_scroll {
            ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = 0.0);
        }
        if (factor - 1.0).abs() > f32::EPSILON {
            let cursor = response
                .hover_pos()
                .map(|pos| cursor_ndc(pos, rect))
                .unwrap_or(egui::Vec2::ZERO);
            view.zoom_by(factor, cursor);
        }
    }
    if response.double_clicked() {
        view = MeshView::default();
    }

    ui.ctx().data_mut(|d| d.insert_temp(id, view));

    // An off-screen canvas would still re-render its offscreen target in prepare().
    if !ui.is_rect_visible(rect) {
        return;
    }

    let clear = wgpu::Color {
        r: f64::from(colors.bg_extreme.r()) / 255.0,
        g: f64::from(colors.bg_extreme.g()) / 255.0,
        b: f64::from(colors.bg_extreme.b()) / 255.0,
        a: 1.0,
    };

    ui.painter().add(egui_wgpu::Callback::new_paint_callback(
        rect,
        MeshCallback {
            mesh_id: Arc::clone(&mesh.file_id),
            vertices: Arc::clone(&mesh.vertices),
            view,
            rect,
            clear,
        },
    ));
}

struct MeshCallback {
    mesh_id: Arc<str>,
    vertices: Arc<Vec<MeshVertex>>,
    view: MeshView,
    rect: egui::Rect,
    clear: wgpu::Color,
}

/// Unclamped widget pixel rect. egui's viewport is `round(max) - round(min)`,
/// which is not `round(size)`, and it then clamps that rect to the screen.
/// The size passed to the color target is clamped again to the device limit;
/// this rect only supplies the origin so the scissor can crop.
fn widget_viewport_px(rect: egui::Rect, pixels_per_point: f32) -> (i32, i32, u32, u32) {
    let left = (pixels_per_point * rect.min.x).round() as i32;
    let top = (pixels_per_point * rect.min.y).round() as i32;
    let right = (pixels_per_point * rect.max.x).round() as i32;
    let bottom = (pixels_per_point * rect.max.y).round() as i32;
    let width = (right - left).max(1) as u32;
    let height = (bottom - top).max(1) as u32;
    (left, top, width, height)
}

/// Check that `(x, y, w, h)` stays within wgpu's viewport validation bounds.
fn viewport_in_wgpu_bounds(x: f32, y: f32, w: f32, h: f32, max_texture_dim: u32) -> bool {
    let max_range = max_texture_dim as f32 * 2.0;
    x >= -max_range && y >= -max_range && x + w <= max_range - 1.0 && y + h <= max_range - 1.0
}

#[derive(Clone, Copy, PartialEq)]
struct DrawnMesh {
    view: MeshView,
    aspect: f32,
    size: [u32; 2],
    clear: wgpu::Color,
}

impl egui_wgpu::CallbackTrait for MeshCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen_descriptor: &egui_wgpu::ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if resources.get::<MeshRenderResources>().is_none() {
            resources.insert(MeshRenderResources::create(
                device,
                wgpu::TextureFormat::Rgba8Unorm,
            ));
        }
        let gpu: &mut MeshRenderResources = resources.get_mut().expect("mesh gpu resources");
        gpu.prepare(
            device,
            queue,
            encoder,
            self,
            screen_descriptor.pixels_per_point,
        );
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(gpu) = resources.get::<MeshRenderResources>() else {
            return;
        };
        if !info.viewport.intersects(info.clip_rect) {
            return;
        }
        // Origin stays on the widget so the scissor can crop the off-screen
        // part. Width and height come from the color target, and origin+extent
        // are checked against wgpu's viewport limits so set_viewport can never
        // fail validation and drop the rest of this egui pass.
        let (left, top, _, _) = widget_viewport_px(info.viewport, info.pixels_per_point);
        let [width, height] = gpu.target_size;
        if width == 0 || height == 0 {
            return;
        }
        let (x, y, w, h) = (left as f32, top as f32, width as f32, height as f32);
        if !viewport_in_wgpu_bounds(x, y, w, h, gpu.max_texture_dim) {
            return;
        }
        render_pass.set_viewport(x, y, w, h, 0.0, 1.0);
        gpu.paint(render_pass);
    }
}

struct MeshRenderResources {
    mesh_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    mesh_bind_group: wgpu::BindGroup,
    vertex_buffer: wgpu::Buffer,
    vertex_count: u32,
    mesh_id: Arc<str>,
    drawn: Option<DrawnMesh>,
    sampler: wgpu::Sampler,
    blit_bind_group_layout: wgpu::BindGroupLayout,
    blit_bind_group: Option<wgpu::BindGroup>,
    color_view: Option<wgpu::TextureView>,
    depth_view: Option<wgpu::TextureView>,
    target_size: [u32; 2],
    max_texture_dim: u32,
}

impl MeshRenderResources {
    fn create(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mesh_preview"),
            source: wgpu::ShaderSource::Wgsl(include_str!("mesh.wgsl").into()),
        });

        let mesh_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("mesh_bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(UNIFORM_BYTES),
                    },
                    count: None,
                }],
            });
        let mesh_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh_pl"),
            bind_group_layouts: &[Some(&mesh_bind_group_layout)],
            immediate_size: 0,
        });

        let vertex_attributes = [
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 12,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 2,
                format: wgpu::VertexFormat::Unorm8x4,
            },
        ];
        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: VERTEX_STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &vertex_attributes,
        };

        let mesh_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mesh_pipeline"),
            layout: Some(&mesh_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_mesh"),
                buffers: &[vertex_layout],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_mesh"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                // STL winding is often inconsistent with the stored normal;
                // culling would punch holes. The shader lights both sides.
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let blit_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("mesh_blit_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        let blit_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh_blit_pl"),
            bind_group_layouts: &[Some(&blit_bind_group_layout)],
            immediate_size: 0,
        });
        let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mesh_blit_pipeline"),
            layout: Some(&blit_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_blit"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_blit"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mesh_uniforms"),
            contents: bytemuck::cast_slice(&[0.0_f32; UNIFORM_FLOATS]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
        });
        let mesh_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh_bg"),
            layout: &mesh_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mesh_vertices"),
            size: 16,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mesh_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self {
            mesh_pipeline,
            blit_pipeline,
            uniform_buffer,
            mesh_bind_group,
            vertex_buffer,
            vertex_count: 0,
            mesh_id: Arc::from(""),
            drawn: None,
            sampler,
            blit_bind_group_layout,
            blit_bind_group: None,
            color_view: None,
            depth_view: None,
            target_size: [0, 0],
            max_texture_dim: device.limits().max_texture_dimension_2d,
        }
    }

    fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        cb: &MeshCallback,
        pixels_per_point: f32,
    ) {
        let vertices_changed = self.mesh_id != cb.mesh_id;
        if vertices_changed {
            self.upload_vertices(device, &cb.vertices);
            self.mesh_id = Arc::clone(&cb.mesh_id);
        }

        let (_, _, width_px, height_px) = widget_viewport_px(cb.rect, pixels_per_point);
        let targets_recreated = self.ensure_targets(device, width_px, height_px);
        // ensure_targets clamps to the device texture limit. Aspect must use
        // that size, or the mesh is drawn into a differently shaped target.
        let [width_px, height_px] = self.target_size;
        let aspect = (width_px as f32 / height_px.max(1) as f32).max(0.0001);
        let drawn = DrawnMesh {
            view: cb.view,
            aspect,
            size: [width_px, height_px],
            clear: cb.clear,
        };
        if !vertices_changed && !targets_recreated && self.drawn.as_ref() == Some(&drawn) {
            return;
        }

        queue.write_buffer(
            &self.uniform_buffer,
            0,
            bytemuck::cast_slice(&cb.view.uniforms(aspect)),
        );

        let Some(color_view) = self.color_view.as_ref() else {
            return;
        };
        let Some(depth_view) = self.depth_view.as_ref() else {
            return;
        };

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mesh_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(cb.clear),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if self.vertex_count > 0 {
                pass.set_pipeline(&self.mesh_pipeline);
                pass.set_bind_group(0, &self.mesh_bind_group, &[]);
                pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
                pass.draw(0..self.vertex_count, 0..1);
            }
        }

        self.drawn = Some(drawn);
    }

    fn upload_vertices(&mut self, device: &wgpu::Device, vertices: &[MeshVertex]) {
        self.vertex_count = vertices.len() as u32;
        if vertices.is_empty() {
            return;
        }
        self.vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mesh_vertices"),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, width: u32, height: u32) -> bool {
        let max_dim = device.limits().max_texture_dimension_2d;
        let width = width.clamp(1, max_dim);
        let height = height.clamp(1, max_dim);
        if self.target_size == [width, height] && self.color_view.is_some() {
            return false;
        }

        let color = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mesh_color"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mesh_depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        self.blit_bind_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mesh_blit_bg"),
            layout: &self.blit_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        }));
        self.color_view = Some(color_view);
        self.depth_view = Some(depth_view);
        self.target_size = [width, height];
        true
    }

    fn paint(&self, render_pass: &mut wgpu::RenderPass<'_>) {
        let Some(bind_group) = self.blit_bind_group.as_ref() else {
            return;
        };
        render_pass.set_pipeline(&self.blit_pipeline);
        render_pass.set_bind_group(0, bind_group, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_normals_are_scale_independent() {
        for size in [1.0e-20, 1.0e-5, 1.0, 1.0e20] {
            let mut acc = MeshAccumulator::with_cap(1);
            acc.push_triangle(None, [0.0; 3], [0.0, size, 0.0], [0.0, 0.0, size]);
            assert_eq!(acc.vertices[0].normal, [1.0, 0.0, 0.0]);
        }
        assert_eq!(face_normal(Vec3::ZERO, Vec3::Y, Vec3::Y), Vec3::Z);
    }

    #[test]
    fn large_finite_normals_keep_their_direction() {
        let mut acc = MeshAccumulator::with_cap(1);
        acc.push_triangle(
            Some([0.0, 1.0e20, 0.0]),
            [0.0; 3],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        );
        assert_eq!(acc.vertices[0].normal, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn large_finite_meshes_are_centered_without_overflow() {
        for vertices in [
            [[0.0, 0.0, 0.0], [0.0, 1.0e20, 0.0], [0.0, 0.0, 1.0e20]],
            [[-f32::MAX, 0.0, 0.0], [f32::MAX, 0.0, 0.0], [0.0, 1.0, 0.0]],
            [
                [2.0e38, 0.0, 0.0],
                [3.0e38, 0.0, 0.0],
                [2.0e38, 1.0e38, 0.0],
            ],
        ] {
            let mut acc = MeshAccumulator::with_cap(1);
            acc.push_triangle(None, vertices[0], vertices[1], vertices[2]);
            let mesh = acc
                .finish("test", "test", "STL", TriangleCount::Exact(1))
                .unwrap();
            assert!(mesh.extents.iter().all(|n| n.is_finite()));
            let positions = mesh
                .vertices
                .iter()
                .map(|v| Vec3::from(v.position))
                .collect::<Vec<_>>();
            assert!(
                positions
                    .iter()
                    .all(|p| p.is_finite() && p.length() <= FIT_RADIUS + 1e-5)
            );
            assert!(positions[0].distance(positions[1]) > 0.1);
        }
    }

    #[test]
    fn tiny_meshes_fill_the_preview() {
        let mut acc = MeshAccumulator::with_cap(1);
        acc.push_triangle(None, [0.0; 3], [1e-9, 0.0, 0.0], [0.0, 1e-9, 0.0]);
        let mesh = acc
            .finish("tiny", "tiny", "STL", TriangleCount::Exact(1))
            .unwrap();
        let radius = mesh
            .vertices
            .iter()
            .map(|v| Vec3::from(v.position).length())
            .fold(0.0, f32::max);
        assert!((radius - FIT_RADIUS).abs() < 1e-5, "{radius}");
    }

    #[cfg(unix)]
    #[test]
    fn identity_distinguishes_non_utf8_paths() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::PathBuf;

        let a = DirEntryMeta {
            path: PathBuf::from(OsStr::from_bytes(b"/tmp/\xff.stl")),
            modified: UNIX_EPOCH,
        };
        let b = DirEntryMeta {
            path: PathBuf::from(OsStr::from_bytes(b"/tmp/\xfe.stl")),
            modified: UNIX_EPOCH,
        };
        assert_ne!(identity(&a).1, identity(&b).1);
    }

    #[cfg(feature = "snapshot")]
    #[test]
    fn mesh_render_gpu() {
        let mut acc = MeshAccumulator::with_cap(1);
        acc.push_triangle(None, [-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]);
        let mesh = acc
            .finish("test", "gpu-test", "STL", TriangleCount::Exact(1))
            .unwrap();
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(128.0, 128.0))
            .wgpu()
            .build_ui(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(100.0, 100.0), egui::Sense::hover());
                ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                    rect,
                    MeshCallback {
                        mesh_id: Arc::clone(&mesh.file_id),
                        vertices: Arc::clone(&mesh.vertices),
                        view: MeshView::default(),
                        rect,
                        clear: wgpu::Color::BLACK,
                    },
                ));
            });
        let image = harness.render().expect("mesh render");
        let drawn_pixels = image
            .pixels()
            .filter(|pixel| {
                let [r, g, b, _] = pixel.0;
                b > r && b > g && b > 30
            })
            .count();
        assert!(
            drawn_pixels > 100,
            "mesh did not appear in GPU output: {drawn_pixels} pixels"
        );
    }

    #[test]
    fn accumulator_normalizes_and_counts() {
        let mut acc = MeshAccumulator::with_cap(PREVIEW_TRIANGLES);
        acc.push_triangle(
            Some([0.0, 0.0, 1.0]),
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [0.0, 4.0, 0.0],
        );
        let mesh = acc
            .finish(
                "part",
                "/tmp/part.stl",
                "STL (Binary)",
                TriangleCount::Exact(1),
            )
            .unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert_eq!(mesh.vertices.len(), 3);
        assert!(!mesh.is_truncated());
        assert!((mesh.extents[0] - 2.0).abs() < 1e-5);
        assert!((mesh.extents[1] - 4.0).abs() < 1e-5);
    }

    #[test]
    fn normalization_does_not_change_vertex_color() {
        let mut acc = MeshAccumulator::with_cap(PREVIEW_TRIANGLES);
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        acc.push_triangle_colors(
            Some([0.0, 0.0, 1.0]),
            [0.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [0.0, 4.0, 0.0],
            [red, green, blue],
        );
        let mesh = acc
            .finish("part", "id", "3MF", TriangleCount::Exact(1))
            .unwrap();
        assert_eq!(mesh.vertices[0].color, red);
        assert_eq!(mesh.vertices[1].color, green);
        assert_eq!(mesh.vertices[2].color, blue);
    }

    #[test]
    fn accumulator_rejects_empty() {
        let acc = MeshAccumulator::with_cap(PREVIEW_TRIANGLES);
        assert!(
            acc.finish("empty", "id", "STL", TriangleCount::Exact(0))
                .is_err()
        );
    }

    #[test]
    fn accumulator_respects_cap() {
        let mut acc = MeshAccumulator::with_cap(1);
        acc.push_triangle(
            Some([0.0, 0.0, 1.0]),
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        acc.push_triangle(
            Some([0.0, 0.0, 1.0]),
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        let mesh = acc
            .finish("part", "id", "STL", TriangleCount::Exact(2))
            .unwrap();
        assert_eq!(mesh.displayed_triangles(), 1);
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(2));
        assert!(mesh.is_truncated());
    }

    #[test]
    fn skipped_triangles_are_not_reported_as_truncation() {
        let mut acc = MeshAccumulator::with_cap(PREVIEW_TRIANGLES);
        acc.push_triangle(None, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        acc.push_triangle(None, [f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        acc.skip_triangle();
        let mesh = acc
            .finish("part", "id", "STL", TriangleCount::Exact(3))
            .unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert!(!mesh.is_truncated());
    }

    #[test]
    fn finish_keeps_truncated_when_the_total_is_unknown() {
        let mut acc = MeshAccumulator::with_cap(1);
        acc.push_triangle(
            Some([0.0, 0.0, 1.0]),
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        );
        // STEP stops before later shells, so the seen count is a lower bound
        // and must not collapse to the number of stored triangles.
        let mesh = acc
            .finish("part", "id", "STEP", TriangleCount::AtLeast(4))
            .unwrap();
        assert_eq!(mesh.displayed_triangles(), 1);
        assert_eq!(mesh.triangle_count, TriangleCount::AtLeast(4));
        assert!(mesh.is_truncated());
    }

    #[test]
    fn triangle_budget_gates_high_cap_on_file_size() {
        assert_eq!(triangle_budget(0), PREVIEW_TRIANGLES);
        assert_eq!(
            triangle_budget(HIGH_CAP_MIN_FILE_BYTES - 1),
            PREVIEW_TRIANGLES
        );
        assert_eq!(triangle_budget(HIGH_CAP_MIN_FILE_BYTES), HIGH_CAP_TRIANGLES);
    }

    #[test]
    fn default_view_is_trimetric_from_above() {
        let rotation = MeshView::default().rotation;
        let x = rotation * Vec3::X;
        let y = rotation * Vec3::Y;
        let z = rotation * Vec3::Z;
        assert!(z.y > 0.5, "model up should point up the screen, got {z}");
        assert!(
            z.z > 0.0,
            "model up should point toward the camera, got {z}"
        );
        let screen_len = |v: Vec3| v.truncate().length();
        let (sx, sy, sz) = (screen_len(x), screen_len(y), screen_len(z));
        assert!(
            (sx - sy).abs() > 0.05 && (sy - sz).abs() > 0.05 && (sx - sz).abs() > 0.05,
            "trimetric axes should foreshorten differently, got {sx}, {sy}, {sz}"
        );
    }

    fn front_after(drag: egui::Vec2) -> Vec3 {
        orbit_delta(drag) * Vec3::Z
    }

    #[test]
    fn middle_drag_pans_with_the_cursor() {
        let mut view = MeshView::default();
        let rotation = view.rotation;
        let size = egui::vec2(200.0, 100.0);
        view.pan(egui::vec2(50.0, 0.0), size);
        assert!((view.pan.x - 0.5).abs() < 1e-5, "pan x {}", view.pan.x);
        assert!(view.pan.y.abs() < 1e-5, "pan y {}", view.pan.y);
        view.pan(egui::vec2(0.0, 25.0), size);
        assert!(
            (view.pan.y + 0.5).abs() < 1e-5,
            "drag down should move the model down, got {}",
            view.pan.y
        );
        assert_eq!(view.rotation, rotation);
        assert_eq!(view.zoom, 1.0);
    }

    #[test]
    fn alt_drag_yaws_around_model_up_and_pitches_with_pole_clamp() {
        // Side view: model +Z is screen +Y, model -Y is screen +Z.
        let side = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        let mut view = MeshView {
            rotation: side,
            ..MeshView::default()
        };
        let up = view.rotation * Vec3::Z;
        view.orbit_turntable(egui::vec2(20.0, 0.0));
        let up_after_yaw = view.rotation * Vec3::Z;
        assert!(
            (up - up_after_yaw).length() < 1e-5,
            "horizontal drag should yaw around model up, got {up_after_yaw}"
        );

        let mut view = MeshView {
            rotation: side,
            ..MeshView::default()
        };
        view.orbit_turntable(egui::vec2(0.0, 10.0));
        let up_pitched = view.rotation * Vec3::Z;
        assert!(
            up_pitched.z > 0.0 && up_pitched.y > 0.0,
            "drag down should tilt model up toward camera without flipping, got {up_pitched}"
        );

        // Dragging far past the north or south pole must not flip model up upside down.
        view.orbit_turntable(egui::vec2(0.0, 10_000.0));
        let up_clamped_top = view.rotation * Vec3::Z;
        assert!(
            up_clamped_top.y > 0.0,
            "turntable should clamp before flipping upside down at top pole, got {up_clamped_top}"
        );
        view.orbit_turntable(egui::vec2(0.0, -20_000.0));
        let up_clamped_bottom = view.rotation * Vec3::Z;
        assert!(
            up_clamped_bottom.y > 0.0,
            "turntable should clamp before flipping upside down at bottom pole, got {up_clamped_bottom}"
        );
    }

    #[test]
    fn turntable_on_an_upside_down_view_does_not_jump() {
        // Model up points down the screen, e.g. after a trackball flip, with
        // no leveling before the turntable drag.
        let mut view = MeshView {
            rotation: Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
            ..MeshView::default()
        };
        assert!((view.rotation * Vec3::Z).y < -0.99);
        view.orbit_turntable(egui::vec2(1.0, 0.0));
        let up = view.rotation * Vec3::Z;
        // Leveling rolls model up to screen-up; a tiny yaw must not add pitch.
        assert!(up.y > 0.99, "expected leveled upright view, got {up}");
    }

    #[test]
    fn level_floor_leaves_a_top_view_alone() {
        // Looking along model up: the screen projection is numerical noise.
        let mut view = MeshView {
            rotation: Quat::from_rotation_x(1e-7),
            ..MeshView::default()
        };
        let before = view.rotation;
        view.level_floor();
        assert_eq!(view.rotation, before);
    }

    #[test]
    fn widget_viewport_uses_edge_rounding() {
        // round(size) is 1, but round(max) - round(min) is 2.
        let rect = egui::Rect::from_min_max(egui::pos2(0.4, 0.4), egui::pos2(1.6, 1.6));
        let (left, top, width, height) = widget_viewport_px(rect, 1.0);
        assert_eq!((left, top, width, height), (0, 0, 2, 2));
        let naive = (rect.width() * 1.0).round() as u32;
        assert_ne!(width, naive);
    }

    #[test]
    fn viewport_bounds_reject_extreme_scroll_offsets() {
        assert!(viewport_in_wgpu_bounds(-100.0, -100.0, 800.0, 600.0, 8192));
        assert!(!viewport_in_wgpu_bounds(-20_000.0, 0.0, 800.0, 600.0, 8192));
        assert!(!viewport_in_wgpu_bounds(0.0, 16_000.0, 800.0, 600.0, 8192));
    }

    #[test]
    fn alt_levels_model_up_on_the_screen() {
        let mut view = MeshView::default();
        view.rotation = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2) * view.rotation;
        assert!(
            (view.rotation * Vec3::Z).x.abs() > 0.1,
            "precondition: the view is rolled"
        );
        view.level_floor();
        let up = view.rotation * Vec3::Z;
        assert!(up.x.abs() < 1e-4, "roll should be gone, got {up}");
        assert!(up.y > 0.0, "model up should point up the screen, got {up}");
    }

    #[test]
    fn scroll_zooms_toward_the_cursor() {
        let mut view = MeshView {
            pan: egui::vec2(0.4, -0.2),
            ..MeshView::default()
        };
        let cursor = egui::vec2(0.5, 0.25);
        let sample = cursor - view.pan;
        view.zoom_by(2.0, cursor);
        let at_cursor = sample * view.zoom + view.pan;
        assert!(
            (at_cursor - cursor).length() < 1e-5,
            "point under the cursor moved to {at_cursor}"
        );
        assert!((view.zoom - 2.0).abs() < 1e-5);
    }

    #[test]
    fn trackball_drag_right_moves_front_right() {
        let front = front_after(egui::vec2(10.0, 0.0));
        assert!(
            front.x > 0.0,
            "drag right should move the front to +X, got {front}"
        );
    }

    #[test]
    fn trackball_drag_up_moves_front_up() {
        // egui Y-down: moving the cursor up is negative Y.
        let front = front_after(egui::vec2(0.0, -10.0));
        assert!(
            front.y > 0.0,
            "drag up should move the front to +Y, got {front}"
        );
    }

    #[test]
    fn trackball_drag_down_moves_front_down() {
        let front = front_after(egui::vec2(0.0, 10.0));
        assert!(
            front.y < 0.0,
            "drag down should move the front to -Y, got {front}"
        );
    }

    #[test]
    fn default_zoom_fits_aabb_in_ndc() {
        let mut cube = MeshAccumulator::with_cap(12);
        push_cube(&mut cube, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let cube = cube
            .finish("cube", "cube", "STL", TriangleCount::Exact(12))
            .unwrap();
        assert_fits_default_view(&cube.vertices, true);

        let mut bar = MeshAccumulator::with_cap(12);
        push_cube(&mut bar, [0.0, 0.0, 0.0], [8.0, 0.2, 0.2]);
        let bar = bar
            .finish("bar", "bar", "STL", TriangleCount::Exact(12))
            .unwrap();
        assert_fits_default_view(&bar.vertices, false);
    }

    fn push_cube(acc: &mut MeshAccumulator, min: [f32; 3], max: [f32; 3]) {
        let [x0, y0, z0] = min;
        let [x1, y1, z1] = max;
        let v = |x, y, z| [x, y, z];
        let quads = [
            [v(x0, y0, z0), v(x1, y0, z0), v(x1, y1, z0), v(x0, y1, z0)],
            [v(x0, y0, z1), v(x0, y1, z1), v(x1, y1, z1), v(x1, y0, z1)],
            [v(x0, y0, z0), v(x0, y0, z1), v(x1, y0, z1), v(x1, y0, z0)],
            [v(x0, y1, z0), v(x1, y1, z0), v(x1, y1, z1), v(x0, y1, z1)],
            [v(x0, y0, z0), v(x0, y1, z0), v(x0, y1, z1), v(x0, y0, z1)],
            [v(x1, y0, z0), v(x1, y0, z1), v(x1, y1, z1), v(x1, y1, z0)],
        ];
        for [a, b, c, d] in quads {
            acc.push_triangle(None, a, b, c);
            acc.push_triangle(None, a, c, d);
        }
    }

    fn assert_fits_default_view(vertices: &[MeshVertex], expect_large: bool) {
        let rotation = trimetric_rotation();
        let mut max_component = 0.0_f32;
        for v in vertices {
            let p = rotation * Vec3::from(v.position);
            assert!(
                p.x.abs() <= 1.0 && p.y.abs() <= 1.0,
                "default view clips {p}"
            );
            max_component = max_component.max(p.x.abs()).max(p.y.abs());
        }
        if expect_large {
            assert!(
                max_component > 0.5,
                "fit should use the view, got {max_component}"
            );
        }
    }

    #[test]
    fn clip_z_stays_in_range_without_zoom() {
        // Matches `0.5 - rotated.z * 0.25` in mesh.wgsl. Vertices lie in the
        // fit sphere, so |z| is at most FIT_RADIUS.
        const CLIP_Z_SCALE: f32 = 0.25;
        let radius = FIT_RADIUS;
        for z in [-radius, 0.0, radius] {
            let clip = 0.5 - z * CLIP_Z_SCALE;
            assert!(
                (0.0..1.0).contains(&clip),
                "clip z {clip} out of range for model z {z}"
            );
        }
        // Zoom must not be multiplied into z; at zoom=8 the old shader escaped [0, 1].
        let zoomed_old = 0.5 - radius * 8.0 * 0.45;
        assert!(
            !(0.0..1.0).contains(&zoomed_old),
            "sanity: zoomed depth used to clip"
        );
    }
}
