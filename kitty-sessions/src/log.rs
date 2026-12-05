//! An append-only log in Python logging's format, so a log file both versions
//! write to stays one readable stream:
//! `2026-12-05 14:03:01,123 INFO message`.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Log {
    path: Option<PathBuf>,
}

impl Log {
    /// A log at `dir/name`, creating `dir`. Silent if it can't be made, as
    /// nothing a log fails at should stop the picker.
    pub fn open(dir: &std::path::Path, name: &str) -> Self {
        // Created up front, as Python's FileHandler opens its file at setup.
        let path = dir.join(name);
        let ok = std::fs::create_dir_all(dir).is_ok()
            && OpenOptions::new().create(true).append(true).open(&path).is_ok();
        Log { path: ok.then_some(path) }
    }

    pub fn none() -> Self {
        Log { path: None }
    }

    pub fn write(&self, level: &str, message: &str) {
        let Some(path) = &self.path else { return };
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{} {level} {message}", asctime());
        }
    }

    pub fn info(&self, message: &str) {
        self.write("INFO", message);
    }

    pub fn error(&self, message: &str) {
        self.write("ERROR", message);
    }

    pub fn debug(&self, message: &str) {
        self.write("DEBUG", message);
    }
}

/// Local time as `%Y-%m-%d %H:%M:%S,mmm`.
pub fn asctime() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let (y, mo, d, h, mi, s) = local_fields(secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02},{millis:03}")
}

/// glibc's `struct tm`. Only the leading int fields are read; the trailing
/// `tm_gmtoff`/`tm_zone` are sized generously so the call can't write past it.
#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const u8,
    _reserved: [u64; 4],
}

unsafe extern "C" {
    fn localtime_r(time: *const i64, result: *mut Tm) -> *mut Tm;
    fn tzset();
}

fn local_fields(secs: i64) -> (i32, i32, i32, i32, i32, i32) {
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
        _reserved: [0; 4],
    };
    // SAFETY: `secs` and `tm` are valid for the call; localtime_r is the
    // reentrant variant and writes only into `tm`, which is larger than the
    // platform's struct tm. tzset is safe to call at any time.
    let ok = unsafe {
        tzset();
        !localtime_r(&secs, &mut tm).is_null()
    };
    if !ok {
        return (1970, 1, 1, 0, 0, 0);
    }
    (
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn asctime_shape() {
        let t = super::asctime();
        assert_eq!(t.len(), 23, "{t}");
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[19..20], ",");
    }
}
