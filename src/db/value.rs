//! Typed SQLite parameter binding.
//!
//! Values are copied into SQLite with `SQLITE_TRANSIENT`, so caller-owned text
//! and blob buffers only need to live until the bind call returns.

use crate::db::DbError;
use crate::sqlite_vfs::ffi;
use std::collections::BTreeSet;
use std::ffi::{c_int, c_void, CStr, CString};

static EMPTY_BLOB: u8 = 0;

pub struct Null;

pub const NULL: Null = Null;

pub enum Value<'value> {
    Text(&'value str),
    Integer(i64),
    Real(f64),
    Blob(&'value [u8]),
    Null,
}

pub trait ToSql {
    fn bind_to(&self, statement: *mut ffi::sqlite3_stmt, index: c_int) -> Result<(), DbError>;
}

#[doc(hidden)]
pub fn to_sql_ref<T: ToSql>(value: &T) -> &dyn ToSql {
    value
}

impl ToSql for Value<'_> {
    fn bind_to(&self, statement: *mut ffi::sqlite3_stmt, index: c_int) -> Result<(), DbError> {
        match self {
            Value::Text(v) => bind_text(statement, index, v),
            Value::Integer(v) => bind_i64(statement, index, *v),
            Value::Real(v) => bind_f64(statement, index, *v),
            Value::Blob(v) => bind_blob(statement, index, v),
            Value::Null => bind_null(statement, index),
        }
    }
}

macro_rules! impl_to_sql {
    ($($ty:ty => |$s:ident, $stmt:ident, $idx:ident| $body:expr),* $(,)?) => {
        $(
            impl ToSql for $ty {
                fn bind_to(&self, $stmt: *mut ffi::sqlite3_stmt, $idx: c_int) -> Result<(), DbError> {
                    let $s = self;
                    $body
                }
            }
        )*
    };
}

impl_to_sql! {
    &str => |v, s, i| bind_text(s, i, v),
    String => |v, s, i| bind_text(s, i, v),
    i64 => |v, s, i| bind_i64(s, i, *v),
    f64 => |v, s, i| bind_f64(s, i, *v),
    Vec<u8> => |v, s, i| bind_blob(s, i, v),
    &[u8] => |v, s, i| bind_blob(s, i, v),
    Null => |_v, s, i| bind_null(s, i),
}

pub(crate) fn bind_all_with_count(
    statement: *mut ffi::sqlite3_stmt,
    values: &[&dyn ToSql],
    expected: usize,
) -> Result<(), DbError> {
    if values.len() != expected {
        return Err(DbError::ParameterCountMismatch {
            expected,
            actual: values.len(),
        });
    }
    for (index, value) in values.iter().enumerate() {
        let param = c_int::try_from(index + 1).map_err(|_| DbError::TooManyParameters)?;
        value.bind_to(statement, param)?;
    }
    Ok(())
}

pub(crate) fn bind_named_all(
    statement: *mut ffi::sqlite3_stmt,
    values: &[(&str, &dyn ToSql)],
) -> Result<(), DbError> {
    let expected = named_parameters(statement)?;
    let provided: BTreeSet<&str> = values.iter().map(|(name, _)| *name).collect();
    if provided.len() != values.len() || values.len() != expected.len() {
        return Err(DbError::ParameterCountMismatch {
            expected: expected.len(),
            actual: values.len(),
        });
    }
    for name in &expected {
        if !provided.contains(name.as_str()) {
            return Err(DbError::ParameterNotFound(name.clone()));
        }
    }
    for (name, value) in values {
        if !expected.iter().any(|e| e == name) {
            return Err(DbError::ParameterNotFound((*name).to_string()));
        }
        let name_text = CString::new(*name).map_err(|_| DbError::InteriorNul)?;
        let index = unsafe { ffi::sqlite3_bind_parameter_index(statement, name_text.as_ptr()) };
        if index == 0 {
            return Err(DbError::ParameterNotFound((*name).to_string()));
        }
        value.bind_to(statement, index)?;
    }
    Ok(())
}

fn bind_text(statement: *mut ffi::sqlite3_stmt, index: c_int, value: &str) -> Result<(), DbError> {
    let len = c_int::try_from(value.len()).map_err(|_| DbError::TextTooLarge)?;
    bind_result(unsafe {
        ffi::sqlite3_bind_text(
            statement,
            index,
            value.as_ptr().cast(),
            len,
            ffi::SQLITE_TRANSIENT(),
        )
    })
}

fn bind_i64(statement: *mut ffi::sqlite3_stmt, index: c_int, value: i64) -> Result<(), DbError> {
    bind_result(unsafe { ffi::sqlite3_bind_int64(statement, index, value) })
}

fn bind_f64(statement: *mut ffi::sqlite3_stmt, index: c_int, value: f64) -> Result<(), DbError> {
    bind_result(unsafe { ffi::sqlite3_bind_double(statement, index, value) })
}

fn bind_blob(statement: *mut ffi::sqlite3_stmt, index: c_int, value: &[u8]) -> Result<(), DbError> {
    let len = c_int::try_from(value.len()).map_err(|_| DbError::BlobTooLarge)?;
    let ptr = if value.is_empty() {
        (&EMPTY_BLOB as *const u8).cast::<c_void>()
    } else {
        value.as_ptr().cast::<c_void>()
    };
    bind_result(unsafe {
        ffi::sqlite3_bind_blob(statement, index, ptr, len, ffi::SQLITE_TRANSIENT())
    })
}

fn bind_null(statement: *mut ffi::sqlite3_stmt, index: c_int) -> Result<(), DbError> {
    bind_result(unsafe { ffi::sqlite3_bind_null(statement, index) })
}

#[inline(always)]
pub(crate) fn bind_result(rc: c_int) -> Result<(), DbError> {
    if rc == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(DbError::Sqlite(rc, "sqlite bind failed".to_string()))
    }
}

fn named_parameters(statement: *mut ffi::sqlite3_stmt) -> Result<Vec<String>, DbError> {
    let count = usize::try_from(unsafe { ffi::sqlite3_bind_parameter_count(statement) })
        .map_err(|_| DbError::TooManyParameters)?;
    let mut names = Vec::with_capacity(count);
    for index in 1..=count {
        let index_i32 = c_int::try_from(index).map_err(|_| DbError::TooManyParameters)?;
        let name = unsafe { ffi::sqlite3_bind_parameter_name(statement, index_i32) };
        if name.is_null() {
            return Err(DbError::AnonymousParameterInNamedBind { index });
        }
        names.push(
            unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned(),
        );
    }
    Ok(names)
}
