# pdfium-bind

[![Crates.io](https://img.shields.io/crates/v/pdfium-bind.svg)](https://crates.io/crates/pdfium-bind) [![docs.rs](https://img.shields.io/docsrs/pdfium-bind)](https://docs.rs/pdfium-bind)

Rust FFI bindings and a high-level wrapper for [PDFium](https://pdfium.googlesource.com/pdfium/).

The crate embeds a prebuilt PDFium binary.

## Features

Enable exactly one:

- **`libloading`**: Embeds the PDFium dynamic library and loads it at runtime.
- **`static`**: Links PDFium statically at build time. Currently macOS only.

## Configuration

Override the library and headers used at build time:

- `PDFIUM_STATIC_LIB_PATH`: Path to `libpdfium.a` (`static`).
- `PDFIUM_DYNAMIC_LIB_PATH`: Path to the dynamic library (`.so`, `.dylib`, or `.dll`) (`libloading`).
- `PDFIUM_INCLUDE_PATH`: Directory containing the PDFium headers. Required when either library path is set.

When these are unset, the build script downloads a prebuilt binary: [bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) for `libloading`, and [paulocoutinhox/pdfium-lib](https://github.com/paulocoutinhox/pdfium-lib) for `static`.

## Usage

```rust
use pdfium_bind::PdfDocument;
use std::path::Path;

fn main() -> Result<(), String> {
    let path = Path::new("example.pdf");
    let doc = PdfDocument::open(path)?;

    println!("Page count: {}", doc.page_count());
    println!("PDF version: {}", doc.get_pdf_version());

    if let Some(title) = doc.get_metadata_value("Title") {
        println!("Title: {}", title);
    }

    // RGBA pixels for page 0 at 300 DPI.
    let (_pixels, width, height) = doc.render_page(0, 300.0)?;
    println!("Rendered page size: {}x{}", width, height);

    Ok(())
}
```

## Supported platforms

- **macOS** (aarch64, x86_64)
- **Linux** (x86_64, aarch64)
- **Windows** (x86_64, aarch64, x86)
