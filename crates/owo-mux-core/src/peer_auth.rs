//! macOS `AF_UNIX` peer credential and `LOCAL_PEERTOKEN` code-signing verification.
//!
//! Enforces `getpeereid()` effective-UID matching, `getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN)`
//! `audit_token_t` extraction and field cross-checking, and `Security.framework`
//! (`SecCodeCopyGuestWithAttributes` + `SecCodeCheckValidity` + `SecCodeCopySigningInformation`)
//! code-signing identity verification across OwO Mux IPC boundaries (`owo-spec/policies/security.md` §3/§9).

#[cfg(target_os = "macos")]
use std::ffi::{c_char, c_int, c_void};
#[cfg(target_os = "macos")]
use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "macos")]
use std::ptr;
#[cfg(target_os = "macos")]
use std::sync::{Mutex, OnceLock};
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

/// Darwin `audit_token_t` (`unsigned int val[8]`, 32 bytes).
pub type AuditToken = [u32; 8];

/// Index of effective UID (`euid`) inside Darwin `audit_token_t.val[8]`.
pub const AUDIT_TOKEN_EUID_INDEX: usize = 1;
/// Index of process ID (`pid`) inside Darwin `audit_token_t.val[8]`.
pub const AUDIT_TOKEN_PID_INDEX: usize = 5;
/// Expected macOS `launchd` PID for socket-activated user daemons.
pub const LAUNCHD_PID: u32 = 1;
/// Expected Apple code-signing identifier for macOS `launchd`.
pub const LAUNCHD_SIGNING_IDENTIFIER: &str = "com.apple.xpc.launchd";

/// Code-signing identity attributes inspected via macOS `Security.framework`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerCodeSigningIdentity {
    /// Code-signing identifier (`kSecCodeInfoIdentifier`), when present.
    pub signing_identifier: Option<String>,
    /// Developer ID Team Identifier (`kSecCodeInfoTeamIdentifier`), absent on ad-hoc builds.
    pub team_identifier: Option<String>,
    /// Whether `kSecCodeSignatureAdhoc` (`0x0002`) is set on the binary's signature flags.
    pub is_adhoc: bool,
    /// Whether `SecCodeCheckValidity` returned `errSecSuccess` for the running process.
    pub is_valid: bool,
}

/// Verified credentials extracted from a connected macOS `AF_UNIX` stream socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeerCredentials {
    /// Verified peer effective UID (`geteuid()`, or `0` for macOS `launchd` socket activation
    /// when verified via `verify_server_peer_credentials`).
    pub uid: u32,
    /// Peer process ID from `LOCAL_PEERPID`, when available.
    pub pid: Option<u32>,
    /// Kernel-supplied 32-byte `audit_token_t` from `LOCAL_PEERTOKEN`.
    pub audit_token: AuditToken,
    /// Verified `Security.framework` code-signing identity of the peer process.
    pub code_signing: PeerCodeSigningIdentity,
}

/// Validates strict same-UID equality (`peer_uid == self_uid`) for server-side incoming peers.
pub fn validate_same_peer_uid(peer_uid: u32, self_uid: u32) -> Result<u32, String> {
    if peer_uid != self_uid {
        return Err(format!(
            "rejected peer uid {peer_uid} (expected {self_uid})"
        ));
    }
    Ok(peer_uid)
}

/// Validates that a UID 0 server peer on a pre-validated user-owned `0600` socket is macOS
/// `launchd` (`pid == 1`, consistent `LOCAL_PEERTOKEN`, valid non-ad-hoc
/// `com.apple.xpc.launchd` code signature).
pub fn validate_launchd_server_peer(
    peer_uid: u32,
    peer_pid: Option<u32>,
    audit_token: &AuditToken,
    peer_identity: &PeerCodeSigningIdentity,
) -> Result<(), String> {
    if peer_uid != 0 {
        return Err(format!(
            "rejected non-root uid {peer_uid} in launchd socket-activation check"
        ));
    }
    if peer_pid != Some(LAUNCHD_PID) {
        return Err(format!(
            "rejected uid 0 peer with pid {peer_pid:?} (expected launchd pid {LAUNCHD_PID})"
        ));
    }
    validate_audit_token_fields(audit_token, 0, Some(LAUNCHD_PID))?;
    if !peer_identity.is_valid {
        return Err("rejected uid 0 launchd peer with invalid code signature".into());
    }
    if peer_identity.is_adhoc {
        return Err("rejected uid 0 launchd peer with ad-hoc code signature".into());
    }
    if peer_identity.signing_identifier.as_deref() != Some(LAUNCHD_SIGNING_IDENTIFIER) {
        return Err(format!(
            "rejected uid 0 peer with signing identifier {:?} (expected {LAUNCHD_SIGNING_IDENTIFIER:?})",
            peer_identity.signing_identifier
        ));
    }
    Ok(())
}

/// Validates a warm macOS `launchd` socket-activation handoff on a pre-validated user-owned
/// `0600` socket where `getpeereid()` remains `0` from `launchd`'s `listen()`, while
/// `LOCAL_PEERPID` and `LOCAL_PEERTOKEN` belong to the accepting same-UID user daemon.
pub fn validate_launchd_handed_off_same_uid_peer(
    peer_uid: u32,
    self_uid: u32,
    peer_pid: Option<u32>,
    audit_token: &AuditToken,
    self_identity: &PeerCodeSigningIdentity,
    peer_identity: &PeerCodeSigningIdentity,
) -> Result<u32, String> {
    if peer_uid != 0 {
        return Err(format!(
            "rejected non-root uid {peer_uid} in launchd handoff check"
        ));
    }
    if peer_pid == Some(LAUNCHD_PID) {
        return Err(format!(
            "rejected launchd pid {LAUNCHD_PID} in warm launchd handoff check"
        ));
    }
    if audit_token[AUDIT_TOKEN_EUID_INDEX] != self_uid {
        return Err(format!(
            "rejected peer uid 0 with pid {peer_pid:?} (expected {self_uid} or launchd pid {LAUNCHD_PID})"
        ));
    }
    validate_audit_token_fields(audit_token, self_uid, peer_pid)?;
    validate_peer_code_signing(self_identity, peer_identity)?;
    Ok(self_uid)
}

/// Validates that a `LOCAL_PEERTOKEN` `audit_token_t` is non-zero and consistent with `expected_euid`
/// and optional `LOCAL_PEERPID`.
pub fn validate_audit_token_fields(
    audit_token: &AuditToken,
    expected_euid: u32,
    expected_pid: Option<u32>,
) -> Result<(), String> {
    if audit_token.iter().all(|&word| word == 0) {
        return Err("rejected all-zero LOCAL_PEERTOKEN audit token".into());
    }
    let token_euid = audit_token[AUDIT_TOKEN_EUID_INDEX];
    if token_euid != expected_euid {
        return Err(format!(
            "LOCAL_PEERTOKEN euid {token_euid} does not match expected euid {expected_euid}"
        ));
    }
    let token_pid = audit_token[AUDIT_TOKEN_PID_INDEX];
    if token_pid == 0 {
        return Err("LOCAL_PEERTOKEN contains zero pid".into());
    }
    if let Some(pid) = expected_pid
        && token_pid != pid
    {
        return Err(format!(
            "LOCAL_PEERTOKEN pid {token_pid} does not match LOCAL_PEERPID {pid}"
        ));
    }
    Ok(())
}

/// Evaluates fail-closed code-signing policy for an `AF_UNIX` peer against the current process's
/// signing identity:
///
/// - Both self and peer must have valid code signatures (`SecCodeCheckValidity == errSecSuccess`).
/// - **Developer ID signed builds** (`!self.is_adhoc` with a non-empty `team_identifier`): rejects
///   ad-hoc or differently signed peers and requires an exact `team_identifier` match so only
///   sibling OwO components signed by the same Developer ID Team can connect.
/// - **Local dev / ad-hoc builds** (`self.is_adhoc` or missing `team_identifier`): explicitly
///   permits local dev/test peers that pass `getpeereid()`, `LOCAL_PEERTOKEN` validation,
///   `SecCodeCheckValidity`, and expose a non-empty `kSecCodeInfoIdentifier`, while failing closed
///   on invalid or unsigned callers.
pub fn validate_peer_code_signing(
    self_identity: &PeerCodeSigningIdentity,
    peer_identity: &PeerCodeSigningIdentity,
) -> Result<(), String> {
    if !self_identity.is_valid {
        return Err("current process code signature is invalid".into());
    }
    if !peer_identity.is_valid {
        return Err("rejected peer with invalid or untrusted code signature".into());
    }
    if peer_identity
        .signing_identifier
        .as_deref()
        .is_none_or(str::is_empty)
    {
        return Err("rejected unsigned peer without kSecCodeInfoIdentifier".into());
    }
    if !self_identity.is_adhoc {
        let Some(self_team) = self_identity
            .team_identifier
            .as_deref()
            .filter(|team| !team.is_empty())
        else {
            return Err(
                "current signed process lacks a Developer ID team identifier (fail-closed)".into(),
            );
        };
        if peer_identity.is_adhoc {
            return Err(format!(
                "rejected ad-hoc peer against Developer ID build (expected team {self_team})"
            ));
        }
        let peer_team = peer_identity
            .team_identifier
            .as_deref()
            .filter(|team| !team.is_empty());
        if peer_team != Some(self_team) {
            return Err(format!(
                "rejected peer team identifier {:?} (expected {self_team})",
                peer_team
            ));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    const SOL_LOCAL: c_int = 0;
    const LOCAL_PEERPID: c_int = 0x002;
    const LOCAL_PEERTOKEN: c_int = 0x006;

    const K_SEC_CS_DEFAULT_FLAGS: u32 = 0;
    const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
    const K_SEC_CS_NO_NETWORK_ACCESS: u32 = 1 << 29;
    const K_SEC_CODE_SIGNATURE_ADHOC: u32 = 0x0002;
    const ERR_SEC_SUCCESS: i32 = 0;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const MAX_CF_STRING_BYTES: usize = 1024;
    const MAX_VERIFIED_TOKEN_CACHE_ENTRIES: usize = 64;
    const VERIFIED_TOKEN_CACHE_TTL: Duration = Duration::from_secs(30);

    /// Opaque FFI placeholder for CoreFoundation dictionary callback tables.
    #[repr(C)]
    struct CfDictionaryCallBacksOpaque {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        fn getpeereid(fildes: c_int, euid: *mut u32, egid: *mut u32) -> c_int;
        fn geteuid() -> u32;
        fn getsockopt(
            socket: c_int,
            level: c_int,
            option_name: c_int,
            option_value: *mut c_void,
            option_len: *mut u32,
        ) -> c_int;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: CfDictionaryCallBacksOpaque;
        static kCFTypeDictionaryValueCallBacks: CfDictionaryCallBacksOpaque;

        fn CFRelease(cf: *const c_void);
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize)
        -> *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const CfDictionaryCallBacksOpaque,
            value_callbacks: *const CfDictionaryCallBacksOpaque,
        ) -> *const c_void;
        fn CFDictionaryGetValue(the_dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFStringGetTypeID() -> usize;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecGuestAttributeAudit: *const c_void;
        static kSecCodeInfoIdentifier: *const c_void;
        static kSecCodeInfoTeamIdentifier: *const c_void;
        static kSecCodeInfoFlags: *const c_void;

        fn SecCodeCopySelf(flags: u32, self_code: *mut *const c_void) -> i32;
        fn SecCodeCopyGuestWithAttributes(
            host: *const c_void,
            attributes: *const c_void,
            flags: u32,
            guest: *mut *const c_void,
        ) -> i32;
        fn SecCodeCheckValidity(code: *const c_void, flags: u32, requirement: *const c_void)
        -> i32;
        fn SecCodeCopyStaticCode(
            code: *const c_void,
            flags: u32,
            static_code: *mut *const c_void,
        ) -> i32;
        fn SecCodeCopySigningInformation(
            code: *const c_void,
            flags: u32,
            information: *mut *const c_void,
        ) -> i32;
    }

    /// RAII guard calling `CFRelease` on retained CoreFoundation/Security references.
    struct OwnedCfRef(*const c_void);

    impl OwnedCfRef {
        /// Wraps a non-null retained CoreFoundation/Security pointer.
        fn new(ptr: *const c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        /// Returns the underlying retained pointer without transferring ownership.
        fn as_ptr(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for OwnedCfRef {
        /// SAFETY: `OwnedCfRef` holds a retained CoreFoundation/Security object returned by a
        /// `Create`/`Copy` API and releases it exactly once on drop.
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    /// Extracts a UTF-8 `String` from a borrowed `CFStringRef` inside a live `CFDictionary`.
    ///
    /// SAFETY: `ptr` is non-null and borrowed from a live `CFDictionary`; `CFGetTypeID` verifies
    /// `CFStringRef` before `CFStringGetCString` writes into the stack buffer `buf`.
    fn cf_string_to_rust(ptr: *const c_void) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let is_string = unsafe { CFGetTypeID(ptr) == CFStringGetTypeID() };
        if !is_string {
            return None;
        }
        let mut buf = [0u8; MAX_CF_STRING_BYTES];
        let buf_len = isize::try_from(buf.len()).ok()?;
        let ok = unsafe {
            CFStringGetCString(
                ptr,
                buf.as_mut_ptr().cast::<c_char>(),
                buf_len,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok == 0 {
            return None;
        }
        let nul_pos = buf.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&buf[..nul_pos]).ok().map(str::to_owned)
    }

    /// Extracts a `u32` from a borrowed `CFNumberRef` inside a live `CFDictionary`.
    ///
    /// SAFETY: `ptr` is non-null and verified to be a `CFNumberRef` via `CFGetTypeID` before
    /// `CFNumberGetValue` writes into the aligned stack `i64` output.
    fn cf_number_to_u32(ptr: *const c_void) -> Option<u32> {
        if ptr.is_null() {
            return None;
        }
        let is_number = unsafe { CFGetTypeID(ptr) == CFNumberGetTypeID() };
        if !is_number {
            return None;
        }
        let mut val: i64 = 0;
        let ok = unsafe {
            CFNumberGetValue(
                ptr,
                K_CF_NUMBER_SINT64_TYPE,
                (&mut val as *mut i64).cast::<c_void>(),
            )
        };
        if ok == 0 {
            return None;
        }
        if let Ok(unsigned) = u32::try_from(val) {
            Some(unsigned)
        } else {
            i32::try_from(val).ok().map(i32::cast_unsigned)
        }
    }

    /// Validates a live `SecCodeRef` offline (`kSecCSNoNetworkAccess`) and extracts its static
    /// code-signing identifier, team identifier, and ad-hoc flag.
    ///
    /// SAFETY: `code` is a live `SecCodeRef` retained by the caller; all returned CF objects are
    /// immediately wrapped in `OwnedCfRef` RAII guards, and `kSecCodeInfo*` are immutable
    /// `Security.framework` `CFStringRef` constants.
    fn inspect_sec_code(code: *const c_void) -> Result<PeerCodeSigningIdentity, String> {
        if code.is_null() {
            return Err("Security.framework returned null SecCodeRef".into());
        }
        let validity_status =
            unsafe { SecCodeCheckValidity(code, K_SEC_CS_NO_NETWORK_ACCESS, ptr::null()) };
        let is_valid = validity_status == ERR_SEC_SUCCESS;

        let mut raw_static: *const c_void = ptr::null();
        let static_status =
            unsafe { SecCodeCopyStaticCode(code, K_SEC_CS_DEFAULT_FLAGS, &mut raw_static) };
        if static_status != ERR_SEC_SUCCESS {
            return Err(format!(
                "SecCodeCopyStaticCode failed with OSStatus {static_status}"
            ));
        }
        let static_code = OwnedCfRef::new(raw_static)
            .ok_or_else(|| "SecCodeCopyStaticCode returned null".to_string())?;

        let mut raw_info: *const c_void = ptr::null();
        let info_status = unsafe {
            SecCodeCopySigningInformation(
                static_code.as_ptr(),
                K_SEC_CS_SIGNING_INFORMATION,
                &mut raw_info,
            )
        };
        if info_status != ERR_SEC_SUCCESS {
            return Err(format!(
                "SecCodeCopySigningInformation failed with OSStatus {info_status}"
            ));
        }
        let info_dict = OwnedCfRef::new(raw_info)
            .ok_or_else(|| "SecCodeCopySigningInformation returned null".to_string())?;

        let (id_ptr, team_ptr, flags_ptr) = unsafe {
            (
                CFDictionaryGetValue(info_dict.as_ptr(), kSecCodeInfoIdentifier),
                CFDictionaryGetValue(info_dict.as_ptr(), kSecCodeInfoTeamIdentifier),
                CFDictionaryGetValue(info_dict.as_ptr(), kSecCodeInfoFlags),
            )
        };
        let signing_identifier = cf_string_to_rust(id_ptr);
        let team_identifier = cf_string_to_rust(team_ptr);
        let flags = if flags_ptr.is_null() {
            0
        } else {
            cf_number_to_u32(flags_ptr).ok_or_else(|| {
                "Security.framework returned invalid kSecCodeInfoFlags CFNumber".to_string()
            })?
        };
        let is_adhoc = (flags & K_SEC_CODE_SIGNATURE_ADHOC) != 0;

        Ok(PeerCodeSigningIdentity {
            signing_identifier,
            team_identifier,
            is_adhoc,
            is_valid,
        })
    }

    /// Queries and caches the current process's `Security.framework` signing identity.
    ///
    /// SAFETY: `raw_self` is a valid output pointer receiving a retained `SecCodeRef` wrapped
    /// immediately in `OwnedCfRef`.
    pub fn self_code_signing_identity() -> Result<PeerCodeSigningIdentity, String> {
        static SELF_IDENTITY: OnceLock<Result<PeerCodeSigningIdentity, String>> = OnceLock::new();
        SELF_IDENTITY
            .get_or_init(|| {
                let mut raw_self: *const c_void = ptr::null();
                let status = unsafe { SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &mut raw_self) };
                if status != ERR_SEC_SUCCESS {
                    return Err(format!("SecCodeCopySelf failed with OSStatus {status}"));
                }
                let self_code = OwnedCfRef::new(raw_self)
                    .ok_or_else(|| "SecCodeCopySelf returned null".to_string())?;
                inspect_sec_code(self_code.as_ptr())
            })
            .clone()
    }

    /// Returns the bounded TTL cache of recently validated `(AuditToken, PeerCodeSigningIdentity)` pairs.
    fn verified_token_cache() -> &'static Mutex<Vec<(AuditToken, Instant, PeerCodeSigningIdentity)>>
    {
        static CACHE: OnceLock<Mutex<Vec<(AuditToken, Instant, PeerCodeSigningIdentity)>>> =
            OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(Vec::new()))
    }

    /// Resolves and validates a peer process's `Security.framework` identity from its 32-byte
    /// `audit_token_t` (`kSecGuestAttributeAudit`), caching only valid `(pid, pidversion)` tokens
    /// for `VERIFIED_TOKEN_CACHE_TTL`.
    ///
    /// SAFETY: `audit_token` is a 32-byte `[u32; 8]` copied into `CFDataCreate`; `CFDictionaryCreate`
    /// uses static CoreFoundation callback tables and immutable `kSecGuestAttributeAudit`; every
    /// retained CF/Security reference is wrapped in `OwnedCfRef` so early returns never leak.
    pub fn inspect_peer_code_signing_by_audit_token(
        audit_token: &AuditToken,
    ) -> Result<PeerCodeSigningIdentity, String> {
        let now = Instant::now();
        if let Ok(cache) = verified_token_cache().lock()
            && let Some((_, verified_at, cached)) =
                cache.iter().find(|(token, _, _)| token == audit_token)
            && now.saturating_duration_since(*verified_at) <= VERIFIED_TOKEN_CACHE_TTL
        {
            return Ok(cached.clone());
        }
        let token_bytes_len = isize::try_from(std::mem::size_of::<AuditToken>())
            .map_err(|_| "audit_token_t size overflow".to_string())?;
        let raw_data = unsafe {
            CFDataCreate(
                ptr::null(),
                audit_token.as_ptr().cast::<u8>(),
                token_bytes_len,
            )
        };
        let token_data =
            OwnedCfRef::new(raw_data).ok_or_else(|| "CFDataCreate failed".to_string())?;

        let raw_attrs = unsafe {
            let keys = [kSecGuestAttributeAudit];
            let values = [token_data.as_ptr()];
            CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        };
        let attrs =
            OwnedCfRef::new(raw_attrs).ok_or_else(|| "CFDictionaryCreate failed".to_string())?;

        let mut raw_guest: *const c_void = ptr::null();
        let status = unsafe {
            SecCodeCopyGuestWithAttributes(
                ptr::null(),
                attrs.as_ptr(),
                K_SEC_CS_DEFAULT_FLAGS,
                &mut raw_guest,
            )
        };
        if status != ERR_SEC_SUCCESS {
            return Err(format!(
                "SecCodeCopyGuestWithAttributes(LOCAL_PEERTOKEN) failed with OSStatus {status}"
            ));
        }
        let guest_code = OwnedCfRef::new(raw_guest)
            .ok_or_else(|| "SecCodeCopyGuestWithAttributes returned null".to_string())?;
        let identity = inspect_sec_code(guest_code.as_ptr())?;
        if identity.is_valid
            && let Ok(mut cache) = verified_token_cache().lock()
        {
            let verified_at = Instant::now();
            if let Some(existing) = cache.iter_mut().find(|(token, _, _)| token == audit_token) {
                existing.1 = verified_at;
                existing.2 = identity.clone();
            } else {
                if cache.len() >= MAX_VERIFIED_TOKEN_CACHE_ENTRIES {
                    cache.remove(0);
                }
                cache.push((*audit_token, verified_at, identity.clone()));
            }
        }
        Ok(identity)
    }

    /// Queries the peer's 32-byte `audit_token_t` via `getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN)`.
    ///
    /// SAFETY: `token` matches Darwin `audit_token_t` (`unsigned int val[8]`, 32 bytes), `len` is
    /// initialized to `32`, and `getsockopt` fails closed on invalid descriptors.
    pub fn query_peer_audit_token_raw_fd(fd: RawFd) -> Result<AuditToken, String> {
        if fd < 0 {
            return Err("invalid Unix socket file descriptor".into());
        }
        let mut token: AuditToken = [0u32; 8];
        let expected_len = u32::try_from(std::mem::size_of::<AuditToken>())
            .map_err(|_| "audit_token_t size overflow".to_string())?;
        let mut len = expected_len;
        let rc = unsafe {
            getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast::<c_void>(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(format!(
                "getsockopt(LOCAL_PEERTOKEN) failed: {}",
                io::Error::last_os_error()
            ));
        }
        if len != expected_len {
            return Err(format!(
                "getsockopt(LOCAL_PEERTOKEN) returned {len} bytes (expected {expected_len})"
            ));
        }
        Ok(token)
    }

    /// Queries `(peer_uid, self_uid)` via `getpeereid(3)` and `geteuid(2)` on `fd`.
    ///
    /// SAFETY: `peer_uid` and `peer_gid` are aligned stack outputs; `getpeereid` validates `fd`
    /// and fails closed on invalid descriptors; `geteuid()` is thread-safe and infallible on macOS.
    fn query_peer_uid_and_self_raw_fd(fd: RawFd) -> Result<(u32, u32), String> {
        if fd < 0 {
            return Err("invalid Unix socket file descriptor".into());
        }
        let mut peer_uid: u32 = 0;
        let mut peer_gid: u32 = 0;
        let rc = unsafe { getpeereid(fd, &mut peer_uid, &mut peer_gid) };
        if rc != 0 {
            return Err(format!("getpeereid failed: {}", io::Error::last_os_error()));
        }
        let self_uid = unsafe { geteuid() };
        Ok((peer_uid, self_uid))
    }

    /// Queries the peer process ID via `getsockopt(SOL_LOCAL, LOCAL_PEERPID)`.
    ///
    /// SAFETY: `peer_pid_raw` and `pid_len` are aligned stack outputs; `getsockopt` validates `fd`
    /// and fails closed on invalid descriptors.
    fn query_peer_pid_raw_fd(fd: RawFd) -> Result<Option<u32>, String> {
        let mut peer_pid_raw: c_int = 0;
        let mut pid_len = u32::try_from(std::mem::size_of::<c_int>())
            .map_err(|_| "pid_t size overflow".to_string())?;
        let pid_rc = unsafe {
            getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERPID,
                (&mut peer_pid_raw as *mut c_int).cast::<c_void>(),
                &mut pid_len,
            )
        };
        if pid_rc == 0
            && usize::try_from(pid_len).ok() == Some(std::mem::size_of::<c_int>())
            && peer_pid_raw > 0
        {
            Ok(u32::try_from(peer_pid_raw).ok())
        } else {
            Ok(None)
        }
    }

    /// Verifies `LOCAL_PEERTOKEN` and `Security.framework` code-signing identity for a same-UID peer.
    fn verify_same_uid_code_signing_raw_fd(
        fd: RawFd,
        peer_uid: u32,
        pid: Option<u32>,
    ) -> Result<VerifiedPeerCredentials, String> {
        let audit_token = query_peer_audit_token_raw_fd(fd)?;
        validate_audit_token_fields(&audit_token, peer_uid, pid)?;

        let self_identity = self_code_signing_identity()?;
        let peer_identity = inspect_peer_code_signing_by_audit_token(&audit_token)?;
        validate_peer_code_signing(&self_identity, &peer_identity)?;

        Ok(VerifiedPeerCredentials {
            uid: peer_uid,
            pid,
            audit_token,
            code_signing: peer_identity,
        })
    }

    /// Verifies `getpeereid(3)` effective UID equality against `geteuid()` on `fd`.
    pub fn verify_peer_uid_raw_fd(fd: RawFd) -> Result<u32, String> {
        let (peer_uid, self_uid) = query_peer_uid_and_self_raw_fd(fd)?;
        validate_same_peer_uid(peer_uid, self_uid)
    }

    /// Verifies `getpeereid(3)`, `LOCAL_PEERPID`, `LOCAL_PEERTOKEN`, and `Security.framework`
    /// code-signing identity on `fd` (enforced when `verify_peer_token == true`).
    pub fn verify_peer_code_signing_raw_fd(fd: RawFd) -> Result<VerifiedPeerCredentials, String> {
        let peer_uid = verify_peer_uid_raw_fd(fd)?;
        let pid = query_peer_pid_raw_fd(fd)?;
        verify_same_uid_code_signing_raw_fd(fd, peer_uid, pid)
    }

    /// Verifies full `getpeereid(3)` + `LOCAL_PEERTOKEN` + `Security.framework` credentials on `fd`.
    pub fn verify_peer_credentials_raw_fd(fd: RawFd) -> Result<VerifiedPeerCredentials, String> {
        verify_peer_code_signing_raw_fd(fd)
    }

    /// Client-side peer credential verifier for connecting to a pre-validated user-owned `0600`
    /// Unix socket: accepts same-UID peers via the standard code-signing policy, cold macOS
    /// `launchd` socket activation (`uid == 0`, `pid == 1`, valid non-ad-hoc
    /// `com.apple.xpc.launchd`), and warm `launchd` handoff where `getpeereid()` remains `0` while
    /// `LOCAL_PEERTOKEN` proves a same-UID peer with valid code signing.
    pub fn verify_server_peer_credentials_raw_fd(
        fd: RawFd,
    ) -> Result<VerifiedPeerCredentials, String> {
        let (peer_uid, self_uid) = query_peer_uid_and_self_raw_fd(fd)?;
        let pid = query_peer_pid_raw_fd(fd)?;
        if peer_uid == self_uid {
            return verify_same_uid_code_signing_raw_fd(fd, peer_uid, pid);
        }
        if peer_uid == 0 {
            let audit_token = query_peer_audit_token_raw_fd(fd)?;
            if pid == Some(LAUNCHD_PID) {
                validate_audit_token_fields(&audit_token, 0, Some(LAUNCHD_PID))?;
                let peer_identity = inspect_peer_code_signing_by_audit_token(&audit_token)?;
                validate_launchd_server_peer(peer_uid, pid, &audit_token, &peer_identity)?;
                return Ok(VerifiedPeerCredentials {
                    uid: peer_uid,
                    pid,
                    audit_token,
                    code_signing: peer_identity,
                });
            }
            if audit_token[AUDIT_TOKEN_EUID_INDEX] != self_uid {
                return Err(format!(
                    "rejected peer uid 0 with pid {pid:?} (expected {self_uid} or launchd pid {LAUNCHD_PID})"
                ));
            }
            validate_audit_token_fields(&audit_token, self_uid, pid)?;
            let self_identity = self_code_signing_identity()?;
            let peer_identity = inspect_peer_code_signing_by_audit_token(&audit_token)?;
            let verified_uid = validate_launchd_handed_off_same_uid_peer(
                peer_uid,
                self_uid,
                pid,
                &audit_token,
                &self_identity,
                &peer_identity,
            )?;
            return Ok(VerifiedPeerCredentials {
                uid: verified_uid,
                pid,
                audit_token,
                code_signing: peer_identity,
            });
        }
        Err(format!(
            "rejected peer uid {peer_uid} (expected {self_uid})"
        ))
    }
}

#[cfg(target_os = "macos")]
pub use macos::{
    inspect_peer_code_signing_by_audit_token, query_peer_audit_token_raw_fd,
    verify_peer_code_signing_raw_fd, verify_peer_credentials_raw_fd, verify_peer_uid_raw_fd,
    verify_server_peer_credentials_raw_fd,
};

/// Non-macOS fail-closed stub for raw-FD peer UID verification.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn verify_peer_uid_raw_fd(_fd: RawFd) -> Result<u32, String> {
    Err("peer UID verification requires macOS".into())
}

/// Non-macOS fail-closed stub for raw-FD peer code-signing verification.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn verify_peer_code_signing_raw_fd(_fd: RawFd) -> Result<VerifiedPeerCredentials, String> {
    Err("peer UID and LOCAL_PEERTOKEN verification requires macOS".into())
}

/// Non-macOS fail-closed stub for raw-FD peer credential verification.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn verify_peer_credentials_raw_fd(_fd: RawFd) -> Result<VerifiedPeerCredentials, String> {
    Err("peer UID and LOCAL_PEERTOKEN verification requires macOS".into())
}

/// Non-macOS fail-closed stub for client-side raw-FD server peer credential verification.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn verify_server_peer_credentials_raw_fd(
    _fd: RawFd,
) -> Result<VerifiedPeerCredentials, String> {
    Err("peer UID and LOCAL_PEERTOKEN verification requires macOS".into())
}

/// Verifies `getpeereid()` effective UID equality on a connected `UnixStream`.
#[cfg(unix)]
pub fn verify_peer_uid(stream: &UnixStream) -> Result<u32, String> {
    verify_peer_uid_raw_fd(stream.as_raw_fd())
}

/// Verifies `getpeereid()` effective UID, `LOCAL_PEERTOKEN` `audit_token_t` consistency, and
/// `Security.framework` code-signing identity on a connected `UnixStream`.
#[cfg(unix)]
pub fn verify_peer_credentials(stream: &UnixStream) -> Result<VerifiedPeerCredentials, String> {
    verify_peer_code_signing_raw_fd(stream.as_raw_fd())
}

/// Client-side verifier for connecting to a pre-validated user-owned `0600` Unix socket,
/// accepting same-UID peers, cold macOS `launchd` socket activation (`pid == 1`,
/// `com.apple.xpc.launchd`), and warm `launchd` handoff to a same-UID user daemon.
#[cfg(unix)]
pub fn verify_server_peer_credentials(
    stream: &UnixStream,
) -> Result<VerifiedPeerCredentials, String> {
    verify_server_peer_credentials_raw_fd(stream.as_raw_fd())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_audit_token_fields_accepts_consistent_token_and_rejects_invalid_tokens() {
        let valid: AuditToken = [501, 501, 20, 501, 20, 4242, 100_000, 99];
        assert!(validate_audit_token_fields(&valid, 501, Some(4242)).is_ok());
        assert!(validate_audit_token_fields(&valid, 501, None).is_ok());

        let all_zero: AuditToken = [0; 8];
        assert!(validate_audit_token_fields(&all_zero, 0, None).is_err());

        assert!(validate_audit_token_fields(&valid, 502, Some(4242)).is_err());
        assert!(validate_audit_token_fields(&valid, 501, Some(9999)).is_err());

        let zero_pid: AuditToken = [501, 501, 20, 501, 20, 0, 100_000, 99];
        assert!(validate_audit_token_fields(&zero_pid, 501, None).is_err());
    }

    #[test]
    fn validate_peer_code_signing_enforces_developer_id_team_and_fails_closed_on_untrusted_peers() {
        let signed_self = PeerCodeSigningIdentity {
            signing_identifier: Some("dev.constdecimalserrno.owo-mux".into()),
            team_identifier: Some("ABCDE12345".into()),
            is_adhoc: false,
            is_valid: true,
        };
        let same_team_peer = PeerCodeSigningIdentity {
            signing_identifier: Some("dev.constdecimalserrno.owo-speak".into()),
            team_identifier: Some("ABCDE12345".into()),
            is_adhoc: false,
            is_valid: true,
        };
        let wrong_team_peer = PeerCodeSigningIdentity {
            signing_identifier: Some("com.attacker.tool".into()),
            team_identifier: Some("ZZZZZ99999".into()),
            is_adhoc: false,
            is_valid: true,
        };
        let adhoc_peer = PeerCodeSigningIdentity {
            signing_identifier: Some("local-dev-bin".into()),
            team_identifier: None,
            is_adhoc: true,
            is_valid: true,
        };
        let invalid_peer = PeerCodeSigningIdentity {
            signing_identifier: Some("dev.constdecimalserrno.owo-speak".into()),
            team_identifier: Some("ABCDE12345".into()),
            is_adhoc: false,
            is_valid: false,
        };

        assert!(validate_peer_code_signing(&signed_self, &same_team_peer).is_ok());
        assert!(validate_peer_code_signing(&signed_self, &wrong_team_peer).is_err());
        assert!(validate_peer_code_signing(&signed_self, &adhoc_peer).is_err());
        assert!(validate_peer_code_signing(&signed_self, &invalid_peer).is_err());

        let dev_self = PeerCodeSigningIdentity {
            signing_identifier: Some("owo-mux-dev".into()),
            team_identifier: None,
            is_adhoc: true,
            is_valid: true,
        };
        let unsigned_peer = PeerCodeSigningIdentity {
            signing_identifier: None,
            team_identifier: None,
            is_adhoc: true,
            is_valid: true,
        };
        assert!(validate_peer_code_signing(&dev_self, &adhoc_peer).is_ok());
        assert!(validate_peer_code_signing(&dev_self, &same_team_peer).is_ok());
        assert!(validate_peer_code_signing(&dev_self, &unsigned_peer).is_err());
        assert!(validate_peer_code_signing(&dev_self, &invalid_peer).is_err());

        let invalid_self = PeerCodeSigningIdentity {
            is_valid: false,
            ..dev_self
        };
        assert!(validate_peer_code_signing(&invalid_self, &adhoc_peer).is_err());

        let signed_without_team = PeerCodeSigningIdentity {
            signing_identifier: Some("dev.constdecimalserrno.owo-mux".into()),
            team_identifier: None,
            is_adhoc: false,
            is_valid: true,
        };
        assert!(validate_peer_code_signing(&signed_without_team, &same_team_peer).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_local_peertoken_extracts_and_verifies_socketpair_and_rejects_invalid_inputs()
    -> Result<(), String> {
        let (stream_a, _stream_b) =
            UnixStream::pair().map_err(|err| format!("UnixStream::pair failed: {err}"))?;
        let creds = verify_peer_credentials(&stream_a)?;
        assert_eq!(creds.audit_token[AUDIT_TOKEN_EUID_INDEX], creds.uid);
        assert_eq!(creds.audit_token[AUDIT_TOKEN_PID_INDEX], std::process::id());
        assert!(creds.code_signing.is_valid);
        assert!(
            creds
                .code_signing
                .signing_identifier
                .as_deref()
                .is_some_and(|id| !id.is_empty())
        );

        assert!(query_peer_audit_token_raw_fd(-1).is_err());
        assert!(verify_peer_credentials_raw_fd(-1).is_err());

        let bogus_token: AuditToken = [0xFFFF_FFFF; 8];
        assert!(inspect_peer_code_signing_by_audit_token(&bogus_token).is_err());

        let server_creds = verify_server_peer_credentials(&stream_a)?;
        assert_eq!(server_creds.uid, creds.uid);
        assert_eq!(server_creds.pid, creds.pid);
        assert!(verify_server_peer_credentials_raw_fd(-1).is_err());
        Ok(())
    }

    #[test]
    fn validate_launchd_server_peer_accepts_pid1_launchd_and_fails_closed_otherwise() {
        let launchd_token: AuditToken = [0, 0, 0, 0, 0, LAUNCHD_PID, 100_000, 1];
        let launchd_identity = PeerCodeSigningIdentity {
            signing_identifier: Some(LAUNCHD_SIGNING_IDENTIFIER.into()),
            team_identifier: None,
            is_adhoc: false,
            is_valid: true,
        };

        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &launchd_token, &launchd_identity)
                .is_ok()
        );

        assert!(
            validate_launchd_server_peer(501, Some(LAUNCHD_PID), &launchd_token, &launchd_identity)
                .is_err()
        );
        assert!(
            validate_launchd_server_peer(0, Some(2), &launchd_token, &launchd_identity).is_err()
        );
        assert!(validate_launchd_server_peer(0, None, &launchd_token, &launchd_identity).is_err());

        let wrong_pid_token: AuditToken = [0, 0, 0, 0, 0, 2, 100_000, 1];
        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &wrong_pid_token, &launchd_identity)
                .is_err()
        );
        let wrong_euid_token: AuditToken = [0, 501, 0, 0, 0, LAUNCHD_PID, 100_000, 1];
        assert!(
            validate_launchd_server_peer(
                0,
                Some(LAUNCHD_PID),
                &wrong_euid_token,
                &launchd_identity
            )
            .is_err()
        );
        let zero_token: AuditToken = [0; 8];
        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &zero_token, &launchd_identity)
                .is_err()
        );

        let adhoc_launchd = PeerCodeSigningIdentity {
            is_adhoc: true,
            ..launchd_identity.clone()
        };
        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &launchd_token, &adhoc_launchd)
                .is_err()
        );

        let invalid_launchd = PeerCodeSigningIdentity {
            is_valid: false,
            ..launchd_identity.clone()
        };
        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &launchd_token, &invalid_launchd)
                .is_err()
        );

        let wrong_id = PeerCodeSigningIdentity {
            signing_identifier: Some("com.apple.other".into()),
            ..launchd_identity.clone()
        };
        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &launchd_token, &wrong_id).is_err()
        );

        let missing_id = PeerCodeSigningIdentity {
            signing_identifier: None,
            ..launchd_identity
        };
        assert!(
            validate_launchd_server_peer(0, Some(LAUNCHD_PID), &launchd_token, &missing_id)
                .is_err()
        );
    }

    #[test]
    fn server_side_peer_uid_validation_rejects_uid_zero_for_non_root_process() -> Result<(), String>
    {
        assert_eq!(validate_same_peer_uid(501, 501), Ok(501));
        let Err(err) = validate_same_peer_uid(0, 501) else {
            return Err("expected server-side peer UID validation to reject uid 0".into());
        };
        assert!(err.contains("rejected peer uid 0 (expected 501)"), "{err}");
        Ok(())
    }

    #[test]
    fn validate_launchd_handed_off_same_uid_peer_accepts_warm_daemon_and_fails_closed()
    -> Result<(), String> {
        let self_uid = 501;
        let daemon_pid = 26_298;
        let warm_daemon_token: AuditToken = [501, self_uid, 20, 501, 20, daemon_pid, 100_000, 42];
        let signed_self = PeerCodeSigningIdentity {
            signing_identifier: Some("dev.constdecimalserrno.owo-mux".into()),
            team_identifier: Some("ABCDE12345".into()),
            is_adhoc: false,
            is_valid: true,
        };
        let same_team_daemon = PeerCodeSigningIdentity {
            signing_identifier: Some("dev.constdecimalserrno.owod".into()),
            team_identifier: Some("ABCDE12345".into()),
            is_adhoc: false,
            is_valid: true,
        };

        let verified_uid = validate_launchd_handed_off_same_uid_peer(
            0,
            self_uid,
            Some(daemon_pid),
            &warm_daemon_token,
            &signed_self,
            &same_team_daemon,
        )?;
        assert_eq!(verified_uid, self_uid);

        let root_non_launchd_token: AuditToken = [0, 0, 0, 0, 0, daemon_pid, 100_000, 42];
        let Err(root_err) = validate_launchd_handed_off_same_uid_peer(
            0,
            self_uid,
            Some(daemon_pid),
            &root_non_launchd_token,
            &signed_self,
            &same_team_daemon,
        ) else {
            return Err("expected true root non-launchd peer to be rejected".into());
        };
        assert!(
            root_err.contains("rejected peer uid 0 with pid Some(26298) (expected 501 or launchd pid 1)"),
            "{root_err}"
        );

        let foreign_uid_token: AuditToken = [502, 502, 20, 502, 20, daemon_pid, 100_000, 42];
        assert!(
            validate_launchd_handed_off_same_uid_peer(
                0,
                self_uid,
                Some(daemon_pid),
                &foreign_uid_token,
                &signed_self,
                &same_team_daemon,
            )
            .is_err()
        );

        let mismatched_pid_token: AuditToken = [501, self_uid, 20, 501, 20, 99_999, 100_000, 42];
        assert!(
            validate_launchd_handed_off_same_uid_peer(
                0,
                self_uid,
                Some(daemon_pid),
                &mismatched_pid_token,
                &signed_self,
                &same_team_daemon,
            )
            .is_err()
        );

        let wrong_team_daemon = PeerCodeSigningIdentity {
            signing_identifier: Some("com.attacker.daemon".into()),
            team_identifier: Some("ZZZZZ99999".into()),
            is_adhoc: false,
            is_valid: true,
        };
        assert!(
            validate_launchd_handed_off_same_uid_peer(
                0,
                self_uid,
                Some(daemon_pid),
                &warm_daemon_token,
                &signed_self,
                &wrong_team_daemon,
            )
            .is_err()
        );

        let invalid_sig_daemon = PeerCodeSigningIdentity {
            is_valid: false,
            ..same_team_daemon.clone()
        };
        assert!(
            validate_launchd_handed_off_same_uid_peer(
                0,
                self_uid,
                Some(daemon_pid),
                &warm_daemon_token,
                &signed_self,
                &invalid_sig_daemon,
            )
            .is_err()
        );

        assert!(
            validate_launchd_handed_off_same_uid_peer(
                0,
                self_uid,
                Some(LAUNCHD_PID),
                &warm_daemon_token,
                &signed_self,
                &same_team_daemon,
            )
            .is_err()
        );

        assert!(
            validate_launchd_handed_off_same_uid_peer(
                501,
                self_uid,
                Some(daemon_pid),
                &warm_daemon_token,
                &signed_self,
                &same_team_daemon,
            )
            .is_err()
        );

        Ok(())
    }
}
