// Include the generated PDFium bindings

mod bindgen;

#[cfg(feature = "static")]
mod static_lib;
#[cfg(feature = "static")]
pub use static_lib::*;

#[cfg(all(feature = "libloading", not(feature = "static")))]
mod dynamic_lib;
#[cfg(all(feature = "libloading", not(feature = "static")))]
pub use dynamic_lib::*;

#[cfg(all(feature = "static", feature = "libloading"))]
compile_error!("pdfium-bind feature `static` cannot be combined with `libloading`.");

#[cfg(all(not(feature = "static"), not(feature = "libloading")))]
compile_error!("pdfium-bind requires either the `static` or the `libloading` feature.");
