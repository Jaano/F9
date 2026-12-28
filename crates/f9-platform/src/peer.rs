//! Who is on the other end of a local socket, and whose code signature it carries.

use std::ffi::c_void;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

use core_foundation::base::{CFType, TCFType};
use core_foundation::data::CFData;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use security_framework::os::macos::code_signing::{
    Flags, GuestAttributes, SecCode, SecRequirement,
};

const SOL_LOCAL: libc::c_int = 0;
const LOCAL_PEERTOKEN: libc::c_int = 0x006;
/// `kSecCSSigningInformation`.
const SIGNING_INFORMATION: u32 = 1 << 1;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecCodeInfoTeamIdentifier: CFStringRef;

    fn SecCodeCopySigningInformation(
        code: *const c_void,
        flags: u32,
        information: *mut CFDictionaryRef,
    ) -> i32;
}

/// One run of a program. A PID is reused, but `version` differs for every new image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessId {
    pub pid: i32,
    pub version: u32,
}

/// The audit token of a socket's peer.
#[derive(Debug, Clone, Copy)]
pub struct Peer([u32; 8]);

impl Peer {
    /// The process that last used the other end of `stream`.
    pub fn of(stream: &UnixStream) -> io::Result<Self> {
        let mut token = [0_u32; 8];
        let mut length = libc::socklen_t::try_from(size_of_val(&token)).unwrap_or_default();
        // SAFETY: `token` is writable for `length` bytes and the descriptor is open.
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast(),
                &raw mut length,
            )
        };
        if status == 0 {
            Ok(Self(token))
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[must_use]
    pub const fn process(&self) -> ProcessId {
        ProcessId {
            pid: i32::from_ne_bytes(self.0[5].to_ne_bytes()),
            version: self.0[7],
        }
    }

    /// Checks the running code of the peer against a code signing requirement.
    pub fn satisfies(&self, requirement: &str) -> io::Result<()> {
        let bytes: Vec<u8> = self.0.iter().flat_map(|word| word.to_ne_bytes()).collect();
        let token = CFData::from_buffer(&bytes);
        let mut attributes = GuestAttributes::new();
        attributes.set_audit_token(token.as_concrete_TypeRef());
        let requirement: SecRequirement = requirement.parse().map_err(io::Error::other)?;
        SecCode::copy_guest_with_attribues(None, &attributes, Flags::NONE)
            .and_then(|code| code.check_validity(Flags::NONE, &requirement))
            .map_err(io::Error::other)
    }
}

pub fn own_process() -> io::Result<ProcessId> {
    let (near, _far) = UnixStream::pair()?;
    Ok(Peer::of(&near)?.process())
}

/// The team that signed this program; `None` for ad hoc and unsigned builds.
#[must_use]
pub fn signing_team() -> Option<String> {
    let code = SecCode::for_self(Flags::NONE).ok()?;
    let mut information: CFDictionaryRef = std::ptr::null();
    // SAFETY: `code` is a live code object and `information` is a valid out pointer.
    let status = unsafe {
        SecCodeCopySigningInformation(
            code.as_CFTypeRef(),
            SIGNING_INFORMATION,
            &raw mut information,
        )
    };
    if status != 0 || information.is_null() {
        return None;
    }
    // SAFETY: the dictionary is returned with a reference that this takes over.
    let information: CFDictionary<CFString, CFType> =
        unsafe { TCFType::wrap_under_create_rule(information) };
    // SAFETY: the key is a constant string owned by Security.
    let key = unsafe { CFString::wrap_under_get_rule(kSecCodeInfoTeamIdentifier) };
    let team = information.find(&key)?.downcast::<CFString>()?;
    Some(team.to_string())
}
