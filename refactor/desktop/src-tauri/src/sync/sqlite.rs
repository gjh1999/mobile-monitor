//! 通过系统 SQLite 动态库访问 SQLite，避免引入需要 C 编译器的第三方 crate。
//!
//! Windows 使用系统自带的 `winsqlite3.dll`（找不到时依次尝试 `sqlite3.dll` 和
//! `LANXI_SQLITE3_DLL`）。Unix 使用 `dlopen` 加载 `libsqlite3`。
//! 只使用 SQLite 的稳定 C API，所有语句参数按位置绑定。

use crate::error::{Result, SyncError};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uchar, c_void};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;
const SQLITE_NULL: c_int = 5;
const SQLITE_TRANSIENT: *const c_void = usize::MAX as *const c_void;

type OpenV2 = unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type CloseV2 = unsafe extern "C" fn(*mut c_void) -> c_int;
type ErrMsg = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type BusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Exec = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut c_void,
    *mut c_void,
    *mut *mut c_char,
) -> c_int;
type PrepareV2 = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type Step = unsafe extern "C" fn(*mut c_void) -> c_int;
type Finalize = unsafe extern "C" fn(*mut c_void) -> c_int;
type BindText =
    unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, *const c_void) -> c_int;
type BindInt64 = unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int;
type BindNull = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type ColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_uchar;
type ColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type ColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
type ColumnType = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Changes = unsafe extern "C" fn(*mut c_void) -> c_int;
type LibVersion = unsafe extern "C" fn() -> *const c_char;
type Free = unsafe extern "C" fn(*mut c_void);

struct Api {
    open_v2: OpenV2,
    close_v2: CloseV2,
    errmsg: ErrMsg,
    busy_timeout: BusyTimeout,
    exec: Exec,
    prepare_v2: PrepareV2,
    step: Step,
    finalize: Finalize,
    bind_text: BindText,
    bind_int64: BindInt64,
    bind_null: BindNull,
    column_text: ColumnText,
    column_bytes: ColumnBytes,
    column_int64: ColumnInt64,
    column_type: ColumnType,
    changes: Changes,
    libversion: LibVersion,
    free: Free,
}

// 函数指针与进程级动态库句柄在进程生命周期内有效；句柄本身不共享可变状态。
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();

fn api() -> Result<&'static Api> {
    match API.get_or_init(load_api) {
        Ok(api) => Ok(api),
        Err(message) => Err(SyncError::Sqlite(message.clone())),
    }
}

#[cfg(windows)]
fn load_api() -> std::result::Result<Api, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    let mut candidates = Vec::new();
    if let Ok(explicit) = std::env::var("LANXI_SQLITE3_DLL") {
        if !explicit.trim().is_empty() {
            candidates.push(explicit);
        }
    }
    candidates.push("winsqlite3.dll".to_string());
    candidates.push("sqlite3.dll".to_string());

    let mut failures = Vec::new();
    for candidate in candidates {
        let wide: Vec<u16> = OsStr::new(&candidate)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() {
            failures.push(format!("{candidate}: not loadable"));
            continue;
        }
        match unsafe { api_from_handle(handle, |name| GetProcAddress(handle, name)) } {
            Ok(api) => return Ok(api),
            Err(message) => failures.push(format!("{candidate}: {message}")),
        }
    }
    Err(format!(
        "无法加载 SQLite 动态库（尝试 {}）。可设置 LANXI_SQLITE3_DLL 指向 sqlite3.dll。",
        failures.join("; ")
    ))
}

#[cfg(unix)]
fn load_api() -> std::result::Result<Api, String> {
    #[cfg_attr(not(target_os = "macos"), link(name = "dl"))]
    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    let candidates = ["libsqlite3.so.0", "libsqlite3.so", "libsqlite3.dylib"];
    let mut failures = Vec::new();
    for candidate in candidates {
        let name = CString::new(candidate).unwrap();
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if handle.is_null() {
            failures.push(format!("{candidate}: not loadable"));
            continue;
        }
        match unsafe { api_from_handle(handle, |symbol| dlsym(handle, symbol)) } {
            Ok(api) => return Ok(api),
            Err(message) => failures.push(format!("{candidate}: {message}")),
        }
    }
    Err(format!(
        "无法加载 SQLite 动态库（尝试 {}）",
        failures.join("; ")
    ))
}

#[cfg(not(any(windows, unix)))]
fn load_api() -> std::result::Result<Api, String> {
    Err("当前平台不支持动态加载 SQLite".to_string())
}

unsafe fn symbol(
    getter: &mut dyn FnMut(*const c_char) -> *mut c_void,
    name: &CStr,
) -> std::result::Result<*mut c_void, String> {
    let pointer = getter(name.as_ptr());
    if pointer.is_null() {
        Err(format!("missing symbol {}", name.to_string_lossy()))
    } else {
        Ok(pointer)
    }
}

unsafe fn api_from_handle(
    _handle: *mut c_void,
    mut getter: impl FnMut(*const c_char) -> *mut c_void,
) -> std::result::Result<Api, String> {
    macro_rules! get {
        ($name:literal, $ty:ty) => {{
            let name = CString::new($name).unwrap();
            let pointer = symbol(&mut getter, &name)?;
            std::mem::transmute::<*mut c_void, $ty>(pointer)
        }};
    }
    Ok(Api {
        open_v2: get!("sqlite3_open_v2", OpenV2),
        close_v2: get!("sqlite3_close_v2", CloseV2),
        errmsg: get!("sqlite3_errmsg", ErrMsg),
        busy_timeout: get!("sqlite3_busy_timeout", BusyTimeout),
        exec: get!("sqlite3_exec", Exec),
        prepare_v2: get!("sqlite3_prepare_v2", PrepareV2),
        step: get!("sqlite3_step", Step),
        finalize: get!("sqlite3_finalize", Finalize),
        bind_text: get!("sqlite3_bind_text", BindText),
        bind_int64: get!("sqlite3_bind_int64", BindInt64),
        bind_null: get!("sqlite3_bind_null", BindNull),
        column_text: get!("sqlite3_column_text", ColumnText),
        column_bytes: get!("sqlite3_column_bytes", ColumnBytes),
        column_int64: get!("sqlite3_column_int64", ColumnInt64),
        column_type: get!("sqlite3_column_type", ColumnType),
        changes: get!("sqlite3_changes", Changes),
        libversion: get!("sqlite3_libversion", LibVersion),
        free: get!("sqlite3_free", Free),
    })
}

#[derive(Clone, Debug)]
pub enum SqlValue {
    Null,
    Int(i64),
    Text(String),
}

impl From<i64> for SqlValue {
    fn from(value: i64) -> Self {
        SqlValue::Int(value)
    }
}

impl From<&str> for SqlValue {
    fn from(value: &str) -> Self {
        SqlValue::Text(value.to_string())
    }
}

impl From<String> for SqlValue {
    fn from(value: String) -> Self {
        SqlValue::Text(value)
    }
}

impl From<Option<String>> for SqlValue {
    fn from(value: Option<String>) -> Self {
        match value {
            Some(text) => SqlValue::Text(text),
            None => SqlValue::Null,
        }
    }
}

pub struct Connection {
    db: *mut c_void,
    api: &'static Api,
}

unsafe impl Send for Connection {}

impl Connection {
    pub fn open(path: &Path) -> Result<Connection> {
        let api = api()?;
        let text = path.to_string_lossy().to_string();
        let c_path = CString::new(text)
            .map_err(|_| SyncError::Sqlite(format!("路径包含 NUL: {}", path.display())))?;
        let mut db: *mut c_void = ptr::null_mut();
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX;
        let rc = unsafe { (api.open_v2)(c_path.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != SQLITE_OK || db.is_null() {
            let message = if db.is_null() {
                format!("sqlite3_open_v2 rc={rc}")
            } else {
                unsafe { error_message(api, db) }
            };
            if !db.is_null() {
                unsafe {
                    (api.close_v2)(db);
                }
            }
            return Err(SyncError::Sqlite(message));
        }
        let connection = Connection { db, api };
        unsafe {
            (api.busy_timeout)(connection.db, 5_000);
        }
        connection.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )?;
        Ok(connection)
    }

    pub fn sqlite_version(&self) -> String {
        unsafe {
            let ptr = (self.api.libversion)();
            if ptr.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }

    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        let c_sql = CString::new(sql).map_err(|_| SyncError::Sqlite("SQL 包含 NUL".to_string()))?;
        let mut err: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            (self.api.exec)(
                self.db,
                c_sql.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut err,
            )
        };
        if rc != SQLITE_OK {
            let message = if err.is_null() {
                unsafe { error_message(self.api, self.db) }
            } else {
                let message = unsafe { CStr::from_ptr(err).to_string_lossy().into_owned() };
                unsafe {
                    (self.api.free)(err as *mut c_void);
                }
                message
            };
            return Err(SyncError::Sqlite(message));
        }
        Ok(())
    }

    pub fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<usize> {
        let mut statement = self.prepare(sql)?;
        statement.bind(params)?;
        while let StepResult::Row = statement.step()? {}
        Ok(unsafe { (self.api.changes)(self.db) } as usize)
    }

    pub fn query<T>(
        &self,
        sql: &str,
        params: &[SqlValue],
        mut map: impl FnMut(&Statement) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.prepare(sql)?;
        statement.bind(params)?;
        let mut rows = Vec::new();
        while let StepResult::Row = statement.step()? {
            rows.push(map(&statement)?);
        }
        Ok(rows)
    }

    pub fn query_one<T>(
        &self,
        sql: &str,
        params: &[SqlValue],
        map: impl FnMut(&Statement) -> Result<T>,
    ) -> Result<Option<T>> {
        Ok(self.query(sql, params, map)?.into_iter().next())
    }

    pub fn transaction<T>(&self, body: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.execute_batch("BEGIN IMMEDIATE")?;
        match body(self) {
            Ok(value) => {
                self.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(error) => {
                let _ = self.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        let c_sql = CString::new(sql).map_err(|_| SyncError::Sqlite("SQL 包含 NUL".to_string()))?;
        let mut raw: *mut c_void = ptr::null_mut();
        let rc = unsafe {
            (self.api.prepare_v2)(self.db, c_sql.as_ptr(), -1, &mut raw, ptr::null_mut())
        };
        if rc != SQLITE_OK || raw.is_null() {
            return Err(SyncError::Sqlite(unsafe {
                error_message(self.api, self.db)
            }));
        }
        Ok(Statement {
            raw,
            api: self.api,
            db: self.db,
            _marker: std::marker::PhantomData,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe {
            (self.api.close_v2)(self.db);
        }
    }
}

unsafe fn error_message(api: &Api, db: *mut c_void) -> String {
    let ptr = (api.errmsg)(db);
    if ptr.is_null() {
        "unknown sqlite error".to_string()
    } else {
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StepResult {
    Row,
    Done,
}

pub struct Statement<'a> {
    raw: *mut c_void,
    api: &'static Api,
    db: *mut c_void,
    _marker: std::marker::PhantomData<&'a Connection>,
}

impl<'a> Statement<'a> {
    pub fn bind(&mut self, params: &[SqlValue]) -> Result<()> {
        for (index, value) in params.iter().enumerate() {
            let position = (index + 1) as c_int;
            let rc = match value {
                SqlValue::Null => unsafe { (self.api.bind_null)(self.raw, position) },
                SqlValue::Int(number) => unsafe {
                    (self.api.bind_int64)(self.raw, position, *number)
                },
                SqlValue::Text(text) => unsafe {
                    (self.api.bind_text)(
                        self.raw,
                        position,
                        text.as_ptr() as *const c_char,
                        text.len() as c_int,
                        SQLITE_TRANSIENT,
                    )
                },
            };
            if rc != SQLITE_OK {
                return Err(SyncError::Sqlite(unsafe {
                    error_message(self.api, self.db)
                }));
            }
        }
        Ok(())
    }

    pub fn step(&mut self) -> Result<StepResult> {
        let rc = unsafe { (self.api.step)(self.raw) };
        match rc {
            SQLITE_ROW => Ok(StepResult::Row),
            SQLITE_DONE => Ok(StepResult::Done),
            _ => Err(SyncError::Sqlite(unsafe {
                error_message(self.api, self.db)
            })),
        }
    }

    pub fn is_null(&self, column: usize) -> bool {
        unsafe { (self.api.column_type)(self.raw, column as c_int) == SQLITE_NULL }
    }

    pub fn text(&self, column: usize) -> Result<Option<String>> {
        if self.is_null(column) {
            return Ok(None);
        }
        let pointer = unsafe { (self.api.column_text)(self.raw, column as c_int) };
        if pointer.is_null() {
            return Ok(None);
        }
        let length = unsafe { (self.api.column_bytes)(self.raw, column as c_int) };
        if length < 0 {
            return Ok(None);
        }
        let bytes = unsafe { std::slice::from_raw_parts(pointer, length as usize) };
        String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|e| SyncError::Sqlite(format!("列 {column} 不是 UTF-8: {e}")))
    }

    pub fn int64(&self, column: usize) -> i64 {
        unsafe { (self.api.column_int64)(self.raw, column as c_int) }
    }

    pub fn required_text(&self, column: usize) -> Result<String> {
        self.text(column)?
            .ok_or_else(|| SyncError::Sqlite(format!("列 {column} 意外为 NULL")))
    }
}

impl<'a> Drop for Statement<'a> {
    fn drop(&mut self) {
        unsafe {
            (self.api.finalize)(self.raw);
        }
    }
}

pub fn library_version() -> Result<String> {
    let api = api()?;
    Ok(unsafe {
        let ptr = (api.libversion)();
        if ptr.is_null() {
            "unknown".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-work")
            .join(format!(
                "sqlite-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dynamic_sqlite_crud_and_rollback() {
        let dir = test_dir("crud");
        let connection = Connection::open(&dir.join("state.sqlite3")).unwrap();
        assert!(!connection.sqlite_version().is_empty());
        connection
            .execute_batch("CREATE TABLE t(k TEXT PRIMARY KEY, v INTEGER NOT NULL);")
            .unwrap();
        connection
            .execute(
                "INSERT INTO t(k, v) VALUES(?1, ?2)",
                &[SqlValue::from("a"), SqlValue::from(1)],
            )
            .unwrap();
        let value = connection
            .query_one(
                "SELECT v FROM t WHERE k = ?1",
                &[SqlValue::from("a")],
                |row| Ok(row.int64(0)),
            )
            .unwrap();
        assert_eq!(value, Some(1));

        let outcome: Result<()> = connection.transaction(|conn| {
            conn.execute(
                "UPDATE t SET v = ?1 WHERE k = ?2",
                &[SqlValue::from(2), SqlValue::from("a")],
            )?;
            Err(SyncError::Protocol("rollback please".to_string()))
        });
        assert!(outcome.is_err());
        let value = connection
            .query_one(
                "SELECT v FROM t WHERE k = ?1",
                &[SqlValue::from("a")],
                |row| Ok(row.int64(0)),
            )
            .unwrap();
        assert_eq!(value, Some(1));
    }
}
