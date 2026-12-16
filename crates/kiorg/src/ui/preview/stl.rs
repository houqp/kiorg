//! STL file loader that produces a [`MeshMeta`] for the shared mesh preview.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use tracing::warn;

use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{MeshMeta, TriangleCount};
use crate::ui::preview::loading::MeshCancellation;
use crate::ui::preview::mesh::{self, MeshAccumulator};

/// Binary STL header size.
///
/// The header is an 80-byte comment followed by a little-endian `u32` triangle
/// count. Triangle records begin immediately after these 84 bytes.
pub const BINARY_HEADER_LEN: usize = 84;

/// Bytes per binary triangle: 3 floats of normal, 9 floats of vertices, then a `u16` attribute.
const BINARY_TRIANGLE_LEN: usize = 50;

/// Number of binary triangles read per chunk (~51 KB) to avoid multi-megabyte temporary buffers.
const BINARY_CHUNK_TRIANGLES: usize = 1024;

/// How many bytes after the header to sample when deciding whether the file is text.
const ASCII_PEEK_LEN: u64 = 1024;

/// Cap per-line warnings in corrupt ASCII STL files before summarizing.
const MAX_ASCII_LINE_WARNINGS: usize = 5;
/// Bound memory used by a single ASCII line, including its line terminator.
const MAX_ASCII_LINE_BYTES: usize = 64 * 1024;

/// Load an STL file (binary or ASCII) into mesh preview metadata.
pub fn load(entry: DirEntryMeta, cancel: &MeshCancellation) -> Result<MeshMeta, String> {
    let (title, file_id) = mesh::identity(&entry);
    let mut file =
        std::fs::File::open(&entry.path).map_err(|e| format!("failed to open STL file: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("failed to stat STL file: {e}"))?
        .len();
    parse(
        &mut file,
        file_len,
        title,
        file_id,
        mesh::triangle_budget(file_len),
        cancel,
    )
}

fn parse<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    title: String,
    file_id: Arc<str>,
    cap: usize,
    cancel: &MeshCancellation,
) -> Result<MeshMeta, String> {
    cancel.check()?;
    if file_len < BINARY_HEADER_LEN as u64 {
        return parse_ascii(reader, title, file_id, cap, cancel);
    }

    let mut header = [0u8; BINARY_HEADER_LEN];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("failed to read STL header: {e}"))?;
    let tri_count = declared_triangle_count(&header);
    // Exact binary layouts need no body peek. Anything else samples the bytes
    // just after the header to tell ASCII from padded or truncated binary.
    let body_peek = if file_len == binary_stl_len(tri_count) {
        Vec::new()
    } else {
        let extra_len = (file_len - BINARY_HEADER_LEN as u64).min(ASCII_PEEK_LEN) as usize;
        let mut extra = vec![0u8; extra_len];
        reader
            .read_exact(&mut extra)
            .map_err(|e| format!("failed to read STL file: {e}"))?;
        extra
    };

    match classify(&header, tri_count, file_len, &body_peek) {
        StlKind::Binary => parse_binary(reader, tri_count, cap, title, file_id, cancel),
        StlKind::Ascii => {
            reader
                .seek(SeekFrom::Start(0))
                .map_err(|e| format!("failed to rewind STL file: {e}"))?;
            parse_ascii(reader, title, file_id, cap, cancel)
        }
        StlKind::Truncated => Err(format!(
            "binary STL is truncated: header declares {tri_count} triangles ({} bytes) but the file has {file_len} bytes",
            binary_stl_len(tri_count)
        )),
    }
}

fn declared_triangle_count(header: &[u8; BINARY_HEADER_LEN]) -> usize {
    let start = BINARY_HEADER_LEN - std::mem::size_of::<u32>();
    u32::from_le_bytes(header[start..].try_into().unwrap()) as usize
}

fn binary_stl_len(triangle_count: usize) -> u64 {
    (BINARY_HEADER_LEN as u64)
        .saturating_add((triangle_count as u64).saturating_mul(BINARY_TRIANGLE_LEN as u64))
}

enum StlKind {
    Binary,
    Ascii,
    /// Binary data shorter than the header's triangle count requires.
    Truncated,
}

/// An exact binary length wins. Otherwise the file is ASCII when its start
/// reads as STL text, binary when it is at least as long as declared
/// (trailing padding), and truncated binary when it is shorter.
fn classify(
    header: &[u8; BINARY_HEADER_LEN],
    tri_count: usize,
    file_len: u64,
    body_peek: &[u8],
) -> StlKind {
    let expected = binary_stl_len(tri_count);
    if file_len == expected {
        StlKind::Binary
    } else if looks_like_ascii_stl(header, body_peek) {
        StlKind::Ascii
    } else if file_len > expected {
        StlKind::Binary
    } else {
        StlKind::Truncated
    }
}

/// `solid` after an optional UTF-8 BOM and whitespace, with no NUL bytes and
/// valid UTF-8 in the sampled prefix. Binary headers often begin with
/// "solid" too, but their float records nearly always contain NUL bytes or
/// invalid UTF-8.
fn looks_like_ascii_stl(header: &[u8], body_peek: &[u8]) -> bool {
    const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

    let sample = [header, body_peek].concat();
    let text = sample.strip_prefix(UTF8_BOM).unwrap_or(&sample);
    let text_start = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(text.len());
    if !starts_with_ignore_ascii_case(&text[text_start..], b"solid") || sample.contains(&0) {
        return false;
    }
    match std::str::from_utf8(&sample) {
        Ok(_) => true,
        // The sample may end in the middle of a multi-byte character.
        Err(e) => e.error_len().is_none(),
    }
}

fn starts_with_ignore_ascii_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn parse_binary<R: Read + Seek>(
    reader: &mut R,
    triangle_count: usize,
    cap: usize,
    title: String,
    file_id: Arc<str>,
    cancel: &MeshCancellation,
) -> Result<MeshMeta, String> {
    if triangle_count == 0 {
        return Err("STL contains no triangles".into());
    }
    let displayed = triangle_count.min(cap);
    reader
        .seek(SeekFrom::Start(BINARY_HEADER_LEN as u64))
        .map_err(|e| format!("failed to seek STL triangles: {e}"))?;

    let mut acc = MeshAccumulator::with_triangle_capacity(cap, displayed);
    let chunk_triangles = triangle_count.min(cap).min(BINARY_CHUNK_TRIANGLES);
    let mut chunk = vec![0u8; chunk_triangles * BINARY_TRIANGLE_LEN];
    let mut remaining = triangle_count;

    while remaining > 0 && !acc.is_full() {
        cancel.check()?;
        let batch = remaining.min(chunk_triangles);
        let buf = &mut chunk[..batch * BINARY_TRIANGLE_LEN];
        reader
            .read_exact(buf)
            .map_err(|e| format!("failed to read STL triangles: {e}"))?;
        for record in buf.as_chunks::<BINARY_TRIANGLE_LEN>().0 {
            let n = f32x3_le(&record[0..12]);
            let v0 = f32x3_le(&record[12..24]);
            let v1 = f32x3_le(&record[24..36]);
            let v2 = f32x3_le(&record[36..48]);
            acc.push_triangle(Some(n), v0, v1, v2);
        }
        remaining -= batch;
        if acc.is_full() {
            break;
        }
    }
    acc.finish(
        title,
        file_id,
        "STL (Binary)",
        TriangleCount::Exact(triangle_count),
    )
}

fn f32x3_le(bytes: &[u8]) -> [f32; 3] {
    [
        f32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        f32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        f32::from_le_bytes(bytes[8..12].try_into().unwrap()),
    ]
}

/// Parser state for the facet currently being read.
enum Facet {
    Outside,
    Open {
        normal: Option<[f32; 3]>,
        verts: [[f32; 3]; 3],
        count: usize,
    },
    /// A bad line was already logged; ignore the rest until `endfacet`.
    Invalid,
}

fn parse_ascii<R: Read>(
    reader: &mut R,
    title: String,
    file_id: Arc<str>,
    cap: usize,
    cancel: &MeshCancellation,
) -> Result<MeshMeta, String> {
    let mut buf_reader = BufReader::new(reader);
    let mut raw_line = String::new();
    let mut acc = MeshAccumulator::with_cap(cap);
    let mut facet = Facet::Outside;
    let mut triangle_count = 0usize;
    let mut line_no = 0usize;
    let mut warnings = 0usize;

    let mut log_invalid = |line_no: usize, detail: &str| {
        warnings += 1;
        if warnings <= MAX_ASCII_LINE_WARNINGS {
            warn!(file = %title, line = line_no, "ASCII STL: {detail}");
        }
    };

    loop {
        if line_no.is_multiple_of(1024) {
            cancel.check()?;
        }
        raw_line.clear();
        let bytes_read = (&mut buf_reader)
            .take((MAX_ASCII_LINE_BYTES + 1) as u64)
            .read_line(&mut raw_line)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::InvalidData {
                    "ASCII STL is not valid UTF-8".to_string()
                } else {
                    format!("failed to read STL file: {e}")
                }
            })?;
        if bytes_read > MAX_ASCII_LINE_BYTES {
            return Err(format!(
                "ASCII STL line exceeds {MAX_ASCII_LINE_BYTES} bytes"
            ));
        }
        if bytes_read == 0 {
            break;
        }
        line_no += 1;
        let line = raw_line.trim();
        let mut tokens = line.split_whitespace();
        let Some(keyword) = tokens.next() else {
            continue;
        };

        if keyword.eq_ignore_ascii_case("facet") {
            if matches!(facet, Facet::Open { .. }) {
                log_invalid(line_no, "previous facet has no `endfacet`; skipping it");
            }
            let normal = match tokens.next() {
                Some(kw) if kw.eq_ignore_ascii_case("normal") => {
                    parse_three_finite_floats(tokens, line)
                }
                _ => Err(format!("expected `facet normal` in `{line}`")),
            };
            // A bad normal is recoverable: the face normal is used instead.
            let normal = normal
                .map_err(|detail| log_invalid(line_no, &format!("{detail}; using face normal")))
                .ok();
            facet = Facet::Open {
                normal,
                verts: [[0.0; 3]; 3],
                count: 0,
            };
        } else if keyword.eq_ignore_ascii_case("vertex") {
            match &mut facet {
                Facet::Outside => log_invalid(line_no, "`vertex` outside a facet; ignoring it"),
                Facet::Invalid => {}
                Facet::Open { count, .. } if *count == 3 => {
                    log_invalid(line_no, "facet has more than 3 vertices; skipping facet");
                    facet = Facet::Invalid;
                }
                Facet::Open { verts, count, .. } => match parse_three_finite_floats(tokens, line) {
                    Ok(v) => {
                        verts[*count] = v;
                        *count += 1;
                    }
                    Err(detail) => {
                        log_invalid(line_no, &format!("{detail}; skipping facet"));
                        facet = Facet::Invalid;
                    }
                },
            }
        } else if keyword.eq_ignore_ascii_case("endfacet") {
            if tokens.next().is_some() {
                log_invalid(
                    line_no,
                    &format!("unexpected tokens in `{line}`; skipping facet"),
                );
                facet = Facet::Invalid;
            }
            match std::mem::replace(&mut facet, Facet::Outside) {
                Facet::Open {
                    normal,
                    verts: [v0, v1, v2],
                    count: 3,
                } => {
                    triangle_count += 1;
                    acc.push_triangle(normal, v0, v1, v2);
                }
                Facet::Open { .. } => {
                    log_invalid(line_no, "facet does not have 3 vertices; skipping facet")
                }
                Facet::Outside => log_invalid(line_no, "`endfacet` without `facet`; ignoring it"),
                Facet::Invalid => {}
            }
        }
    }
    if matches!(facet, Facet::Open { .. }) {
        log_invalid(line_no, "file ended inside a facet; skipping it");
    }

    if warnings > MAX_ASCII_LINE_WARNINGS {
        warn!(
            file = %title,
            suppressed = warnings - MAX_ASCII_LINE_WARNINGS,
            "ASCII STL: suppressed additional invalid-line warnings"
        );
    }

    acc.finish(
        title,
        file_id,
        "STL (ASCII)",
        TriangleCount::Exact(triangle_count),
    )
}

fn parse_three_finite_floats<'a>(
    mut iter: impl Iterator<Item = &'a str>,
    line: &str,
) -> Result<[f32; 3], String> {
    let mut out = [0.0_f32; 3];
    for coord in &mut out {
        let Some(token) = iter.next() else {
            return Err(format!("expected 3 coordinates in `{line}`"));
        };
        let value = token
            .parse::<f32>()
            .map_err(|_| format!("invalid float `{token}` in `{line}`"))?;
        if !value.is_finite() {
            return Err(format!("non-finite coordinate `{token}` in `{line}`"));
        }
        *coord = value;
    }
    if iter.next().is_some() {
        return Err(format!("unexpected extra tokens in `{line}`"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn parse_bytes(bytes: &[u8]) -> Result<MeshMeta, String> {
        parse_bytes_capped(bytes, mesh::triangle_budget(bytes.len() as u64))
    }

    fn parse_bytes_capped(bytes: &[u8], cap: usize) -> Result<MeshMeta, String> {
        parse(
            &mut Cursor::new(bytes),
            bytes.len() as u64,
            "tri.stl".into(),
            Arc::from("tri.stl"),
            cap,
            &MeshCancellation::default(),
        )
    }

    #[test]
    fn binary_processing_stops_when_cancelled() {
        let bytes = binary_triangles(2048);
        let (sender, cancel) = MeshCancellation::test_pair();
        sender.send(()).unwrap();
        let err = parse(
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            "test".into(),
            Arc::from("test"),
            2048,
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
    }

    fn binary_triangles(count: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; BINARY_HEADER_LEN];
        let count_at = BINARY_HEADER_LEN - std::mem::size_of::<u32>();
        bytes[count_at..].copy_from_slice(&count.to_le_bytes());
        let normal = [0.0_f32, 0.0, 1.0];
        for i in 0..count {
            let x = i as f32;
            let v0 = [x, 0.0, 0.0];
            let v1 = [x + 1.0, 0.0, 0.0];
            let v2 = [x, 1.0, 0.0];
            for v in [normal, v0, v1, v2] {
                for c in v {
                    bytes.extend_from_slice(&c.to_le_bytes());
                }
            }
            bytes.extend_from_slice(&0u16.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn parse_binary_triangle() {
        let mesh = parse_bytes(&binary_triangles(1)).unwrap();
        assert_eq!(mesh.format, "STL (Binary)");
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert_eq!(mesh.vertices.len(), 3);
        assert!(!mesh.is_truncated());
        assert!((mesh.extents[0] - 1.0).abs() < 1e-5);
        assert!((mesh.extents[1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn parse_binary_respects_cap_without_full_payload() {
        let mesh = parse_bytes_capped(&binary_triangles(2), 1).unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(2));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert!(mesh.is_truncated());
        assert_eq!(mesh.vertices.len(), 3);
    }

    #[test]
    fn binary_cap_counts_valid_triangles_not_input_records() {
        let mut bytes = binary_triangles(3);
        bytes[BINARY_HEADER_LEN + 12..BINARY_HEADER_LEN + 16]
            .copy_from_slice(&f32::NAN.to_le_bytes());
        let mesh = parse_bytes_capped(&bytes, 1).unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(2));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert!(mesh.is_truncated());
    }

    #[test]
    fn ascii_line_length_is_bounded() {
        let facet = "\nfacet normal 0 0 1\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendfacet\n";
        let valid = format!("solid {}{facet}", "x".repeat(MAX_ASCII_LINE_BYTES - 7));
        assert_eq!(
            parse_bytes(valid.as_bytes()).unwrap().displayed_triangles(),
            1
        );
        for suffix in ["", "\n"] {
            let oversized = format!("solid {}{suffix}", "x".repeat(MAX_ASCII_LINE_BYTES));
            let err = parse_bytes(oversized.as_bytes()).unwrap_err();
            assert!(err.contains("line exceeds"), "{err}");
        }
    }

    #[test]
    fn parse_ascii_triangle() {
        let ascii = b"solid test
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 2 0 0
      vertex 0 3 0
    endloop
  endfacet
endsolid test
";
        let mesh = parse_bytes(ascii).unwrap();
        assert_eq!(mesh.format, "STL (ASCII)");
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_eq!(mesh.vertices.len(), 3);
        assert!((mesh.extents[0] - 2.0).abs() < 1e-5);
        assert!((mesh.extents[1] - 3.0).abs() < 1e-5);
    }

    #[test]
    fn parse_ascii_skips_invalid_facets_and_keeps_valid_ones() {
        let ascii = b"solid test
  facet normal 0 0 1
    outer loop
      vertex foo 1 2 bar 3
      vertex 1 0 0
      vertex 0 1 0
    endloop
  endfacet
  facet normal 0 0 1
    outer loop
      vertex NaN 0 0
      vertex 1 0 0
      vertex 0 1 0
    endloop
  endfacet
  facet\t  normal 0 0 1
    outer loop
      vertex_ignored 9 9 9
      vertex 0 0 0
      vertex 2 0 0
      vertex 0 3 0
    endloop
  endfacet
endsolid test
";
        let mesh = parse_bytes(ascii).unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert!(!mesh.is_truncated());
        assert!((mesh.extents[0] - 2.0).abs() < 1e-5);
        assert!((mesh.extents[1] - 3.0).abs() < 1e-5);
    }

    #[test]
    fn parse_ascii_counts_past_cap() {
        let ascii = b"solid test
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 1 0 0
      vertex 0 1 0
    endloop
  endfacet
  facet normal 0 0 1
    outer loop
      vertex 2 0 0
      vertex 3 0 0
      vertex 2 1 0
    endloop
  endfacet
endsolid test
";
        let mesh = parse_bytes_capped(ascii, 1).unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(2));
        assert_eq!(mesh.displayed_triangles(), 1);
        assert!(mesh.is_truncated());
    }

    #[test]
    fn truncated_binary_reports_truncation() {
        let bytes = binary_triangles(3);
        let err = parse_bytes(&bytes[..BINARY_HEADER_LEN + BINARY_TRIANGLE_LEN]).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
    }

    #[test]
    fn truncated_binary_with_solid_header_reports_truncation() {
        let mut bytes = binary_triangles(3);
        bytes[..13].copy_from_slice(b"solid exports");
        let err = parse_bytes(&bytes[..BINARY_HEADER_LEN + BINARY_TRIANGLE_LEN]).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
    }

    #[test]
    fn ascii_with_bom_and_leading_whitespace_loads() {
        let ascii = "\u{feff}  solid test
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 2 0 0
      vertex 0 3 0
    endloop
  endfacet
endsolid test
";
        let mesh = parse_bytes(ascii.as_bytes()).unwrap();
        assert_eq!(mesh.format, "STL (ASCII)");
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
    }

    #[test]
    fn binary_nan_triangle_is_not_reported_as_truncation() {
        let mut bytes = binary_triangles(2);
        // First vertex x of the second triangle.
        let at = BINARY_HEADER_LEN + BINARY_TRIANGLE_LEN + 12;
        bytes[at..at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        let mesh = parse_bytes(&bytes).unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert!(!mesh.is_truncated());
    }

    #[test]
    fn parse_ascii_drops_unterminated_facets() {
        let ascii = b"solid test
  facet normal 0 0 1
    outer loop
      vertex 5 5 5
      vertex 6 5 5
      vertex 5 6 5
    endloop
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 2 0 0
      vertex 0 3 0
    endloop
  endfacet extra
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 2 0 0
      vertex 0 3 0
    endloop
  endfacet
  facet normal 0 0 1
endsolid test
";
        let mesh = parse_bytes(ascii).unwrap();
        assert_eq!(mesh.triangle_count, TriangleCount::Exact(1));
        assert!((mesh.extents[0] - 2.0).abs() < 1e-5);
    }

    #[test]
    fn reject_empty() {
        assert!(parse_bytes(b"solid empty\nendsolid empty\n").is_err());
        assert!(parse_bytes(&[0u8; BINARY_HEADER_LEN]).is_err());
        // Longer than a binary header, with no facets: ASCII, not truncated binary.
        let long_empty = format!("solid {}\nendsolid\n", "x".repeat(120));
        let err = parse_bytes(long_empty.as_bytes()).unwrap_err();
        assert!(err.contains("no triangles"), "{err}");
    }
}
