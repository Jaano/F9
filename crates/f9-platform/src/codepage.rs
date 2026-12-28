//! DOS codepage tables and the user locale, both from CoreFoundation.

use std::ffi::c_void;

type CfRef = *const c_void;

#[repr(C)]
struct CfRange {
    location: isize,
    length: isize,
}

const UTF8_ENCODING: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringConvertWindowsCodepageToEncoding(codepage: u32) -> u32;
    fn CFStringCreateWithBytes(
        allocator: CfRef,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> CfRef;
    fn CFStringGetLength(string: CfRef) -> isize;
    fn CFStringGetCharacters(string: CfRef, range: CfRange, buffer: *mut u16);
    fn CFStringGetCString(string: CfRef, buffer: *mut u8, size: isize, encoding: u32) -> u8;
    fn CFLocaleCopyCurrent() -> CfRef;
    fn CFLocaleGetIdentifier(locale: CfRef) -> CfRef;
    fn CFRelease(value: CfRef);
}

/// The character of every byte in a single-byte `codepage`. Bytes below 128 are ASCII.
#[must_use]
pub fn codepage_table(codepage: u32) -> Option<[char; 256]> {
    // SAFETY: the function takes no pointers.
    let encoding = unsafe { CFStringConvertWindowsCodepageToEncoding(codepage) };
    if encoding == u32::MAX {
        return None;
    }
    let mut table = ['\0'; 256];
    for byte in 0..=u8::MAX {
        table[usize::from(byte)] = if byte.is_ascii() {
            char::from(byte)
        } else {
            // SAFETY: one readable byte is passed; the string is released below.
            let string = unsafe {
                CFStringCreateWithBytes(std::ptr::null(), &raw const byte, 1, encoding, 0)
            };
            if string.is_null() {
                return None;
            }
            let mut unit = 0_u16;
            // SAFETY: `string` is valid and `unit` holds the one unit that is read.
            let single = unsafe {
                let single = CFStringGetLength(string) == 1;
                if single {
                    let range = CfRange {
                        location: 0,
                        length: 1,
                    };
                    CFStringGetCharacters(string, range, &raw mut unit);
                }
                CFRelease(string);
                single
            };
            if !single {
                return None;
            }
            char::from_u32(u32::from(unit))?
        };
    }
    Some(table)
}

/// The current locale identifier, such as `en_US`.
#[must_use]
pub fn user_locale() -> String {
    let mut buffer = [0_u8; 128];
    // SAFETY: the locale is released after its identifier, which it owns, has been copied
    // into `buffer`, whose size is passed along.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return String::new();
        }
        let copied = CFStringGetCString(
            CFLocaleGetIdentifier(locale),
            buffer.as_mut_ptr(),
            isize::try_from(buffer.len()).unwrap_or(0),
            UTF8_ENCODING,
        );
        CFRelease(locale);
        if copied == 0 {
            return String::new();
        }
    }
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(0);
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}
