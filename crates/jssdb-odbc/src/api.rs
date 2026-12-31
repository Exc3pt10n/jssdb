//! The functions of ODBC that are needed here, loaded when they are first used. So this program
//! starts without ODBC too, and nothing has to be installed to build it.

use libloading::Library;
use std::ffi::c_void;
use std::sync::OnceLock;

pub type Handle = *mut c_void;
pub type Ret = i16;

pub const SUCCESS: Ret = 0;
pub const WITH_INFO: Ret = 1;
pub const NO_DATA: Ret = 100;

/// Kinds of handles.
pub const ENV: i16 = 1;
pub const DBC: i16 = 2;
pub const STMT: i16 = 3;

/// Lengths that stand for something else.
pub const NULL_DATA: isize = -1;
pub const NTS: isize = -3;

macro_rules! functions {
    ($($field:ident $symbol:literal ($($arg:ty),*);)*) => {
        pub struct Api {
            $(pub $field: unsafe extern "system" fn($($arg),*) -> Ret,)*
            /// Keeps the functions valid.
            _library: Library,
        }

        impl Api {
            fn from(library: Library) -> Result<Api, String> {
                Ok(Api {
                    // SAFETY: the types are those of the ODBC specification for 64 bits.
                    $($field: *unsafe { library.get($symbol) }.map_err(|e| e.to_string())?,)*
                    _library: library,
                })
            }
        }
    };
}

functions! {
    alloc_handle b"SQLAllocHandle\0" (i16, Handle, *mut Handle);
    free_handle b"SQLFreeHandle\0" (i16, Handle);
    set_env_attr b"SQLSetEnvAttr\0" (Handle, i32, *mut c_void, i32);
    set_connect_attr b"SQLSetConnectAttrW\0" (Handle, i32, *mut c_void, i32);
    set_stmt_attr b"SQLSetStmtAttrW\0" (Handle, i32, *mut c_void, i32);
    driver_connect b"SQLDriverConnectW\0" (Handle, *mut c_void, *const u16, i16, *mut u16, i16, *mut i16, u16);
    disconnect b"SQLDisconnect\0" (Handle);
    end_tran b"SQLEndTran\0" (i16, Handle, i16);
    get_diag_rec b"SQLGetDiagRecW\0" (i16, Handle, i16, *mut u16, *mut i32, *mut u16, i16, *mut i16);
    get_info b"SQLGetInfoW\0" (Handle, u16, *mut c_void, i16, *mut i16);
    drivers b"SQLDriversW\0" (Handle, u16, *mut u16, i16, *mut i16, *mut u16, i16, *mut i16);
    exec_direct b"SQLExecDirectW\0" (Handle, *const u16, i32);
    num_result_cols b"SQLNumResultCols\0" (Handle, *mut i16);
    describe_col b"SQLDescribeColW\0" (Handle, u16, *mut u16, i16, *mut i16, *mut i16, *mut usize, *mut i16, *mut i16);
    bind_col b"SQLBindCol\0" (Handle, u16, i16, *mut c_void, isize, *mut isize);
    fetch b"SQLFetch\0" (Handle);
    get_data b"SQLGetData\0" (Handle, u16, i16, *mut c_void, isize, *mut isize);
    tables b"SQLTablesW\0" (Handle, *const u16, i16, *const u16, i16, *const u16, i16, *const u16, i16);
    columns b"SQLColumnsW\0" (Handle, *const u16, i16, *const u16, i16, *const u16, i16, *const u16, i16);
    primary_keys b"SQLPrimaryKeysW\0" (Handle, *const u16, i16, *const u16, i16, *const u16, i16);
}

const NAMES: &[&str] = if cfg!(windows) {
    &["odbc32.dll"]
} else if cfg!(target_os = "macos") {
    &["libodbc.2.dylib", "/opt/homebrew/lib/libodbc.2.dylib", "/usr/local/lib/libodbc.2.dylib"]
} else {
    &["libodbc.so.2", "libodbc.so.1", "libodbc.so"]
};

/// The driver manager of this computer, or why there is none.
pub fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    let load = || {
        let mut why = String::new();
        for name in NAMES {
            // SAFETY: loading the driver manager runs only its own set-up code.
            match unsafe { Library::new(name) } {
                Ok(l) => return Api::from(l),
                Err(e) if why.is_empty() => why = e.to_string(),
                Err(_) => {}
            }
        }
        Err(why)
    };
    API.get_or_init(load).as_ref().map_err(String::clone)
}
