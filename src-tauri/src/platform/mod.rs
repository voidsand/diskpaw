//! Call Win32 and COM directly without spawning system commands.

pub mod device;
pub mod fs_win32;
pub mod shell;
pub mod system;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};

/// Convert losslessly to NUL-terminated UTF-16.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Read to the first NUL or end of buffer.
pub fn from_wide(buf: &[u16]) -> OsString {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_round_trip() {
        for s in ["C:\\", "D:\\中文 目录\\a,b \"c\".txt", ""] {
            let w = wide(s);
            assert_eq!(w.last(), Some(&0));
            assert_eq!(from_wide(&w), s);
        }
        // Preserve unpaired surrogates verbatim.
        let lone = OsString::from_wide(&[0x61, 0xD800, 0x62]);
        assert_eq!(wide(&lone), [0x61, 0xD800, 0x62, 0]);
    }
}
