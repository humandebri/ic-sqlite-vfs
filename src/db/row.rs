//! Typed reads from the current SQLite result row.
//!
//! `Row` is only valid until the owning statement is stepped, reset, or
//! finalized. Getters copy text and blob data before returning.

use crate::db::DbError;
use crate::sqlite_vfs::ffi;
use std::ffi::c_int;
use std::marker::PhantomData;
use std::slice;

pub struct Row<'row> {
    raw: *mut ffi::sqlite3_stmt,
    _row: PhantomData<&'row ()>,
}

pub trait FromColumn: Sized {
    const EXPECTED: &'static str;

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextLen(pub usize);

#[derive(Clone, Debug, PartialEq)]
pub enum ColumnValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Row<'_> {
    pub(crate) fn new(raw: *mut ffi::sqlite3_stmt) -> Self {
        Self {
            raw,
            _row: PhantomData,
        }
    }

    pub fn column_count(&self) -> usize {
        usize::try_from(unsafe { ffi::sqlite3_column_count(self.raw) }).unwrap_or(0)
    }

    pub fn get<T: FromColumn>(&self, index: usize) -> Result<T, DbError> {
        let count = self.column_count();
        if index >= count {
            return Err(DbError::ColumnOutOfRange { index, count });
        }
        T::read(self, index)
    }

    pub fn get_value(&self, index: usize) -> Result<ColumnValue, DbError> {
        let count = self.column_count();
        if index >= count {
            return Err(DbError::ColumnOutOfRange { index, count });
        }
        match self.column_type(index)? {
            ffi::SQLITE_NULL => Ok(ColumnValue::Null),
            ffi::SQLITE_INTEGER => Ok(ColumnValue::Integer(self.get::<i64>(index)?)),
            ffi::SQLITE_FLOAT => Ok(ColumnValue::Real(self.get::<f64>(index)?)),
            ffi::SQLITE_TEXT => Ok(ColumnValue::Text(self.get::<String>(index)?)),
            ffi::SQLITE_BLOB => Ok(ColumnValue::Blob(self.get::<Vec<u8>>(index)?)),
            _ => Ok(ColumnValue::Null),
        }
    }

    // Count SQLite payload before the user mapper can allocate owned values.
    // NULL = 0, INTEGER/REAL = 8, TEXT/BLOB = sqlite3_column_bytes.
    pub(crate) fn payload_bytes(&self) -> u64 {
        let count = unsafe { ffi::sqlite3_column_count(self.raw) };
        (0..count).fold(0_u64, |total, index| {
            let bytes = match unsafe { ffi::sqlite3_column_type(self.raw, index) } {
                ffi::SQLITE_INTEGER | ffi::SQLITE_FLOAT => 8,
                ffi::SQLITE_TEXT | ffi::SQLITE_BLOB => {
                    unsafe { ffi::sqlite3_column_bytes(self.raw, index) }.max(0) as u64
                }
                _ => 0,
            };
            total.saturating_add(bytes)
        })
    }

    fn column_type(&self, index: usize) -> Result<c_int, DbError> {
        let idx = c_int::try_from(index).map_err(|_| DbError::ColumnOutOfRange {
            index,
            count: self.column_count(),
        })?;
        Ok(unsafe { ffi::sqlite3_column_type(self.raw, idx) })
    }

    fn checked_typed_index(
        &self,
        index: usize,
        expected_code: c_int,
        expected: &'static str,
    ) -> Result<c_int, DbError> {
        let actual = self.column_type(index)?;
        if actual != expected_code {
            return Err(DbError::TypeMismatch {
                index,
                expected,
                actual: type_name(actual),
            });
        }
        c_int::try_from(index).map_err(|_| DbError::TooManyParameters)
    }
}

impl FromColumn for String {
    const EXPECTED: &'static str = "TEXT";

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError> {
        let idx = row.checked_typed_index(index, ffi::SQLITE_TEXT, Self::EXPECTED)?;
        let text = unsafe { ffi::sqlite3_column_text(row.raw, idx) };
        let len = usize::try_from(unsafe { ffi::sqlite3_column_bytes(row.raw, idx) })
            .map_err(|_| DbError::TextTooLarge)?;
        if len == 0 || text.is_null() {
            return Ok(String::new());
        }
        let bytes = unsafe { slice::from_raw_parts(text.cast::<u8>(), len) };
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

impl FromColumn for TextLen {
    const EXPECTED: &'static str = "TEXT";

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError> {
        let idx = row.checked_typed_index(index, ffi::SQLITE_TEXT, Self::EXPECTED)?;
        usize::try_from(unsafe { ffi::sqlite3_column_bytes(row.raw, idx) })
            .map(TextLen)
            .map_err(|_| DbError::TextTooLarge)
    }
}

impl FromColumn for i64 {
    const EXPECTED: &'static str = "INTEGER";

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError> {
        let idx = row.checked_typed_index(index, ffi::SQLITE_INTEGER, Self::EXPECTED)?;
        Ok(unsafe { ffi::sqlite3_column_int64(row.raw, idx) })
    }
}

impl FromColumn for f64 {
    const EXPECTED: &'static str = "REAL";

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError> {
        let idx = row.checked_typed_index(index, ffi::SQLITE_FLOAT, Self::EXPECTED)?;
        Ok(unsafe { ffi::sqlite3_column_double(row.raw, idx) })
    }
}

impl FromColumn for Vec<u8> {
    const EXPECTED: &'static str = "BLOB";

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError> {
        let idx = row.checked_typed_index(index, ffi::SQLITE_BLOB, Self::EXPECTED)?;
        let ptr = unsafe { ffi::sqlite3_column_blob(row.raw, idx) };
        let len = usize::try_from(unsafe { ffi::sqlite3_column_bytes(row.raw, idx) })
            .map_err(|_| DbError::BlobTooLarge)?;
        if len == 0 || ptr.is_null() {
            return Ok(Vec::new());
        }
        Ok(unsafe { slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec())
    }
}

impl<T: FromColumn> FromColumn for Option<T> {
    const EXPECTED: &'static str = T::EXPECTED;

    fn read(row: &Row<'_>, index: usize) -> Result<Self, DbError> {
        if row.column_type(index)? == ffi::SQLITE_NULL {
            Ok(None)
        } else {
            T::read(row, index).map(Some)
        }
    }
}

pub(crate) fn type_name(code: c_int) -> &'static str {
    match code {
        ffi::SQLITE_INTEGER => "INTEGER",
        ffi::SQLITE_FLOAT => "REAL",
        ffi::SQLITE_TEXT => "TEXT",
        ffi::SQLITE_BLOB => "BLOB",
        ffi::SQLITE_NULL => "NULL",
        _ => "UNKNOWN",
    }
}
