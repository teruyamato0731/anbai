//! Private bridge for the installed ROS C YAML parser and rclcpp resolver.
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

#[repr(C)]
struct Item {
    kind: i32,
    name: *const c_char,
    count: usize,
    integer: i64,
    real: f64,
    string: *const c_char,
}

unsafe extern "C" {
    fn anbai_read_open(path: *const c_char, node: *const c_char) -> *mut c_void;
    fn anbai_read_open_selector(path: *const c_char, selector: *const c_char) -> *mut c_void;
    fn anbai_read_close(handle: *mut c_void);
    fn anbai_read_count(handle: *const c_void) -> usize;
    fn anbai_read_item(handle: *const c_void, p: usize, e: usize, out: *mut Item) -> i32;
    fn anbai_effective_open(
        path: *const c_char,
        node: *const c_char,
        with_origins: i32,
        allow_unmatched: i32,
    ) -> *mut c_void;
    fn anbai_effective_selector_count(handle: *const c_void) -> usize;
    fn anbai_effective_selector(handle: *const c_void, index: usize) -> *const c_char;
    fn anbai_effective_matched_count(handle: *const c_void) -> usize;
    fn anbai_effective_matched(handle: *const c_void, index: usize) -> *const c_char;
    fn anbai_effective_origin(handle: *const c_void, index: usize) -> *const c_char;
    fn anbai_effective_close(handle: *mut c_void);
    fn anbai_effective_count(handle: *const c_void) -> usize;
    fn anbai_effective_item(handle: *const c_void, p: usize, e: usize, out: *mut Item) -> i32;
}

#[derive(Clone, Copy)]
enum Reader {
    Exact,
    Selector,
    Effective {
        with_origins: bool,
        allow_unmatched: bool,
    },
}

struct Handle(NonNull<c_void>, Reader);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: open returned this unique owner; it is closed exactly once.
        unsafe {
            match self.1 {
                Reader::Exact | Reader::Selector => anbai_read_close(self.0.as_ptr()),
                Reader::Effective { .. } => anbai_effective_close(self.0.as_ptr()),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Value {
    Bool(bool),
    Int(i64),
    Double(u64),
    String(String),
    Array(i32, Vec<Value>),
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

impl Handle {
    fn open(path: &Path, fqn: &str, reader: Reader) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let node = CString::new(fqn)?;
        // SAFETY: both strings live for the call; the C side owns only parsed data.
        NonNull::new(unsafe {
            match reader {
                Reader::Exact => anbai_read_open(path.as_ptr(), node.as_ptr()),
                Reader::Selector => anbai_read_open_selector(path.as_ptr(), node.as_ptr()),
                Reader::Effective {
                    with_origins,
                    allow_unmatched,
                } => anbai_effective_open(
                    path.as_ptr(),
                    node.as_ptr(),
                    i32::from(with_origins),
                    i32::from(allow_unmatched),
                ),
            }
        })
        .map(|handle| Self(handle, reader))
        .ok_or_else(|| "could not read ROS parameters for target".into())
    }
    fn item(&self, p: usize, e: usize) -> Result<Item> {
        let mut item = Item {
            kind: 0,
            name: std::ptr::null(),
            count: 0,
            integer: 0,
            real: 0.0,
            string: std::ptr::null(),
        };
        // SAFETY: handle is alive, output storage is valid, C validates indexes.
        let success = unsafe {
            match self.1 {
                Reader::Exact | Reader::Selector => {
                    anbai_read_item(self.0.as_ptr(), p, e, &mut item)
                }
                Reader::Effective { .. } => anbai_effective_item(self.0.as_ptr(), p, e, &mut item),
            }
        };
        if success == 0 {
            return Err("invalid or unsupported parameter".into());
        }
        Ok(item)
    }
    // Copy a borrowed native string before the owner drops. Only called with
    // fields returned by item() for this handle.
    fn copy_string(&self, ptr: *const c_char) -> Result<String> {
        if ptr.is_null() {
            return Err("null string".into());
        }
        // SAFETY: the native handle owns the NUL-terminated string while self lives.
        Ok(unsafe { CStr::from_ptr(ptr) }.to_str()?.to_owned())
    }
    fn atom(&self, item: &Item) -> Result<Value> {
        Ok(match item.kind {
            1 | 6 => Value::Bool(item.integer != 0),
            2 | 7 => Value::Int(item.integer),
            3 | 8 if item.real.is_finite() => Value::Double(item.real.to_bits()),
            4 | 9 => Value::String(self.copy_string(item.string)?),
            _ => return Err("unsupported parameter or non-finite number".into()),
        })
    }
    fn read(&self) -> Result<BTreeMap<String, Value>> {
        let mut values = BTreeMap::new();
        // SAFETY: the owned handle stays live for the entire iteration.
        let count = unsafe {
            match self.1 {
                Reader::Exact | Reader::Selector => anbai_read_count(self.0.as_ptr()),
                Reader::Effective { .. } => anbai_effective_count(self.0.as_ptr()),
            }
        };
        for p in 0..count {
            let first = self.item(p, 0)?;
            let name = self.copy_string(first.name)?;
            let value = if first.kind >= 6 {
                let mut items = Vec::new();
                for e in 0..first.count {
                    let item = self.item(p, e)?;
                    if item.kind != first.kind || item.count != first.count {
                        return Err("inconsistent array".into());
                    }
                    items.push(self.atom(&item)?);
                }
                Value::Array(first.kind, items)
            } else {
                self.atom(&first)?
            };
            if values.insert(name, value).is_some() {
                return Err("duplicate native parameter name".into());
            }
        }
        if values.is_empty()
            && !matches!(
                self.1,
                Reader::Effective {
                    allow_unmatched: true,
                    ..
                }
            )
        {
            return Err("empty parameter map".into());
        }
        Ok(values)
    }
}

pub(super) fn read(path: &Path, fqn: &str) -> Result<BTreeMap<String, Value>> {
    Handle::open(path, fqn, Reader::Exact)?.read()
}

pub(super) fn read_selector(path: &Path, selector: &str) -> Result<BTreeMap<String, Value>> {
    Handle::open(path, selector, Reader::Selector)?.read()
}

pub(super) fn read_effective(path: &Path, fqn: &str) -> Result<BTreeMap<String, Value>> {
    Handle::open(
        path,
        fqn,
        Reader::Effective {
            with_origins: false,
            allow_unmatched: false,
        },
    )?
    .read()
}

pub(super) struct Provenance {
    pub(super) selectors: Vec<String>,
    pub(super) matched_selectors: Vec<String>,
    pub(super) origins: BTreeMap<String, String>,
}

pub(super) fn read_effective_with_origins(
    path: &Path,
    fqn: &str,
) -> Result<(BTreeMap<String, Value>, Option<Provenance>)> {
    read_effective_provenance(path, fqn, false)
}

pub(super) fn read_effective_provenance(
    path: &Path,
    fqn: &str,
    allow_unmatched: bool,
) -> Result<(BTreeMap<String, Value>, Option<Provenance>)> {
    let handle = Handle::open(
        path,
        fqn,
        Reader::Effective {
            with_origins: true,
            allow_unmatched,
        },
    )?;
    let values = handle.read()?;
    // This is a best-effort source attribution for a read-only display.
    // Return unknown on any incompleteness instead of guessing.
    let provenance = (|| -> Result<Provenance> {
        // SAFETY: the effective handle owns these strings until close.
        let count = unsafe { anbai_effective_selector_count(handle.0.as_ptr()) };
        if count == 0 {
            return Err("native provenance unavailable".into());
        }
        let mut selectors = Vec::with_capacity(count);
        for index in 0..count {
            let ptr = unsafe { anbai_effective_selector(handle.0.as_ptr(), index) };
            selectors.push(handle.copy_string(ptr)?);
        }
        let matched_count = unsafe { anbai_effective_matched_count(handle.0.as_ptr()) };
        let mut matched_selectors = Vec::with_capacity(matched_count);
        for index in 0..matched_count {
            let ptr = unsafe { anbai_effective_matched(handle.0.as_ptr(), index) };
            matched_selectors.push(handle.copy_string(ptr)?);
        }
        let count = unsafe { anbai_effective_count(handle.0.as_ptr()) };
        let mut origins = BTreeMap::new();
        for index in 0..count {
            let item = handle.item(index, 0)?;
            let name = handle.copy_string(item.name)?;
            let ptr = unsafe { anbai_effective_origin(handle.0.as_ptr(), index) };
            let origin = handle.copy_string(ptr)?;
            if origins.insert(name, origin).is_some() {
                return Err("duplicate native provenance".into());
            }
        }
        Ok(Provenance {
            selectors,
            matched_selectors,
            origins,
        })
    })()
    .ok();
    Ok((values, provenance))
}

impl Value {
    pub(super) fn scalar_type(&self) -> Option<&'static str> {
        match self {
            Self::Bool(_) => Some("bool"),
            Self::Int(_) => Some("integer"),
            Self::Double(_) => Some("double"),
            Self::String(_) => Some("string"),
            Self::Array(_, _) => None,
        }
    }
}
