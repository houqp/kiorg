#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]

use std::{fs, io::Write as _, sync::OnceLock};

use libloading::{Library, Symbol};

pub use super::bindgen::*;

const LIBPDFIUM_DYLIB: &[u8] = include_bytes!(env!("PDFIUM_DYNLIB_PATH"));
static LIBPDFIUM_LIB: OnceLock<Library> = OnceLock::new();

fn libpdfium() -> &'static Library {
    LIBPDFIUM_LIB.get_or_init(|| {
        let path = write_private_library();
        let library = unsafe { Library::new(&path) }.unwrap_or_else(|err| {
            let _ = fs::remove_file(&path);
            panic!(
                "failed to load dynamic libpdfium from {}: {err:?}",
                path.display()
            )
        });
        // The load keeps the bytes. Drop the directory entry so another
        // process never opens this copy. A mapped Windows DLL cannot be
        // unlinked until this process exits, so mark it delete-on-close.
        #[cfg(windows)]
        mark_delete_on_close(&path);
        #[cfg(not(windows))]
        let _ = fs::remove_file(&path);
        library
    })
}

fn write_private_library() -> std::path::PathBuf {
    use std::hash::{BuildHasher, RandomState};

    let ext = if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let dir = std::env::temp_dir();
    // Unpredictable name so another user of a shared temp directory cannot
    // reserve every candidate. Mode 0600 keeps a group-writable umask from
    // leaving the library writable before it is loaded.
    for _ in 0..128 {
        let token = RandomState::new().hash_one(0u8);
        let path = dir.join(format!("kiorg-libpdfium-{token:016x}.{ext}"));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("failed to create libpdfium at {}: {err}", path.display()),
        };
        if let Err(err) = file.write_all(LIBPDFIUM_DYLIB) {
            drop(file);
            let _ = fs::remove_file(&path);
            panic!("failed to write libpdfium at {}: {err}", path.display());
        }
        // Close the write handle before LoadLibrary / dlopen.
        drop(file);
        return path;
    }
    panic!("failed to create a private libpdfium temp file");
}

/// POSIX-delete the loaded DLL. The name disappears when this handle closes.
/// The loader's handle keeps the mapping until process exit.
#[cfg(windows)]
fn mark_delete_on_close(path: &std::path::Path) {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const DELETE: u32 = 0x0001_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_DISPOSITION_INFO_EX: i32 = 21;
    const FILE_DISPOSITION_FLAG_DELETE: u32 = 1;
    const FILE_DISPOSITION_FLAG_POSIX_SEMANTICS: u32 = 2;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetFileInformationByHandle(
            hfile: *mut std::ffi::c_void,
            file_information_class: i32,
            file_information: *const std::ffi::c_void,
            buffer_size: u32,
        ) -> i32;
    }

    let Ok(file) = fs::OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        let _ = fs::remove_file(path);
        return;
    };

    #[repr(C)]
    struct FileDispositionInfoEx {
        flags: u32,
    }
    let info = FileDispositionInfoEx {
        flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FILE_DISPOSITION_INFO_EX,
            &info as *const FileDispositionInfoEx as *const std::ffi::c_void,
            std::mem::size_of_val(&info) as u32,
        )
    };
    drop(file);
    if ok == 0 {
        let _ = fs::remove_file(path);
    }
}

#[inline]
fn bind<'a, T>(function: &[u8]) -> Symbol<'a, T> {
    unsafe { libpdfium().get(function).unwrap() }
}

macro_rules! dylib_cfn {
    ($name:ident ( $($arg_name:ident : $arg_type:ty),* $(,)? ) $(-> $ret_type:ty)?) => {
        #[allow(clippy::too_many_arguments)]
        pub unsafe fn $name($($arg_name : $arg_type),*) $(-> $ret_type)? {
            static LOCK: OnceLock<unsafe extern "C" fn($($arg_type),*) $(-> $ret_type)?> = OnceLock::new();
            let f = LOCK.get_or_init(|| {
                let symbol: Symbol<'static, unsafe extern "C" fn($($arg_type),*) $(-> $ret_type)?> =
                    bind(concat!(stringify!($name), "\0").as_bytes());
                *symbol
            });
            f($($arg_name),*)
        }
    };
}

dylib_cfn!(FPDF_InitLibrary());

dylib_cfn!(
    FPDF_LoadDocument(
        file_path: *const std::os::raw::c_char,
        password: *const std::os::raw::c_char,
    ) -> FPDF_DOCUMENT
);

dylib_cfn!(FPDF_GetPageCount(document: FPDF_DOCUMENT) -> std::os::raw::c_int);

dylib_cfn!(
    FPDF_GetFileVersion(
        document: FPDF_DOCUMENT,
        fileVersion: *mut std::os::raw::c_int,
    ) -> std::os::raw::c_int
);

dylib_cfn!(
    FPDF_GetMetaText(
        document: FPDF_DOCUMENT,
        tag: FPDF_BYTESTRING,
        buffer: *mut std::os::raw::c_void,
        buflen: std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong
);

dylib_cfn!(FPDF_LoadPage(document: FPDF_DOCUMENT, page_index: std::os::raw::c_int) -> FPDF_PAGE);

dylib_cfn!(FPDF_GetPageWidthF(page: FPDF_PAGE) -> f32);

dylib_cfn!(FPDF_GetPageHeightF(page: FPDF_PAGE) -> f32);

dylib_cfn!(FPDF_ClosePage(page: FPDF_PAGE));

dylib_cfn!(
    FPDFBitmap_CreateEx(
        width: std::os::raw::c_int,
        height: std::os::raw::c_int,
        format: std::os::raw::c_int,
        first_scan: *mut std::os::raw::c_void,
        stride: std::os::raw::c_int,
    ) -> FPDF_BITMAP
);

dylib_cfn!(
    FPDFBitmap_FillRect(
        bitmap: FPDF_BITMAP,
        left: std::os::raw::c_int,
        top: std::os::raw::c_int,
        width: std::os::raw::c_int,
        height: std::os::raw::c_int,
        color: std::os::raw::c_uint,
    )
);

dylib_cfn!(
    FPDF_RenderPageBitmap(
        bitmap: FPDF_BITMAP,
        page: FPDF_PAGE,
        start_x: std::os::raw::c_int,
        start_y: std::os::raw::c_int,
        size_x: std::os::raw::c_int,
        size_y: std::os::raw::c_int,
        rotate: std::os::raw::c_int,
        flags: std::os::raw::c_int,
    )
);

dylib_cfn!(FPDFBitmap_Destroy(bitmap: FPDF_BITMAP));

dylib_cfn!(FPDF_CloseDocument(document: FPDF_DOCUMENT));
dylib_cfn!(FPDF_GetLastError() -> std::os::raw::c_ulong);
