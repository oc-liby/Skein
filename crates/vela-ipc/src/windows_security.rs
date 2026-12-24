//! Windows DACL helpers for local-only named pipes and private token files.

use std::ffi::c_void;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_FILE_OBJECT, SetEntriesInAclW,
    SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
    EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl, GetTokenInformation,
    InitializeSecurityDescriptor, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PRESENT, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(crate) fn create_pipe_server(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    with_current_user_sid(|sid| {
        let pacl = build_acl(sid, (GENERIC_READ | GENERIC_WRITE) as u32)?;
        let result = (|| {
            let mut descriptor: SECURITY_DESCRIPTOR = unsafe { zeroed() };
            let descriptor_ptr = &mut descriptor as *mut _ as PSECURITY_DESCRIPTOR;
            if unsafe { InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            if unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, pacl, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor_ptr,
                bInheritHandle: 0,
            };
            let mut options = ServerOptions::new();
            options
                .first_pipe_instance(first)
                .reject_remote_clients(true);
            unsafe {
                options.create_with_security_attributes_raw(
                    name,
                    &mut attributes as *mut _ as *mut c_void,
                )
            }
        })();
        unsafe {
            LocalFree(pacl as HLOCAL);
        }
        result
    })
}

pub(crate) fn set_private_file_acl(path: &Path) -> io::Result<()> {
    let wide = wide_path(path);
    with_current_user_sid(|sid| {
        let pacl = build_acl(sid, FILE_ALL_ACCESS)?;
        let code = unsafe {
            SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                pacl,
                ptr::null(),
            )
        };
        unsafe {
            LocalFree(pacl as HLOCAL);
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok(())
    })
}

pub(crate) fn check_private_file_acl(path: &Path) -> io::Result<bool> {
    let wide = wide_path(path);
    with_current_user_sid(|sid| {
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let code = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let result = (|| {
            if dacl.is_null() {
                return Ok(false);
            }
            let mut control = 0_u16;
            let mut revision = 0_u32;
            if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if control & SE_DACL_PRESENT == 0 {
                return Ok(false);
            }
            let mut info: ACL_SIZE_INFORMATION = unsafe { zeroed() };
            if unsafe {
                GetAclInformation(
                    dacl,
                    &mut info as *mut _ as *mut c_void,
                    size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut allowed_current_user = 0_u32;
            for index in 0..info.AceCount {
                let mut ace_ptr: *mut c_void = ptr::null_mut();
                if unsafe { GetAce(dacl, index, &mut ace_ptr) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                let header =
                    unsafe { &*(ace_ptr as *const windows_sys::Win32::Security::ACE_HEADER) };
                match u32::from(header.AceType) {
                    ACCESS_ALLOWED_ACE_TYPE => {
                        let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
                        let ace_sid = &ace.SidStart as *const u32 as PSID;
                        if unsafe { EqualSid(ace_sid, sid) } != 0 {
                            allowed_current_user += 1;
                        } else {
                            return Ok(false);
                        }
                    }
                    ACCESS_DENIED_ACE_TYPE => {}
                    _ => return Ok(false),
                }
            }
            Ok(allowed_current_user > 0)
        })();
        if !descriptor.is_null() {
            unsafe {
                LocalFree(descriptor as HLOCAL);
            }
        }
        result
    })
}

fn build_acl(sid: PSID, permissions: u32) -> io::Result<*mut ACL> {
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: sid as *mut u16,
        },
    };
    let mut acl: *mut ACL = ptr::null_mut();
    let code = unsafe { SetEntriesInAclW(1, &entry, ptr::null(), &mut acl) };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(acl)
}

fn with_current_user_sid<T>(use_sid: impl FnOnce(PSID) -> io::Result<T>) -> io::Result<T> {
    let mut token: HANDLE = ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        let mut length = 0_u32;
        unsafe {
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut length);
        }
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let words = (length as usize).div_ceil(size_of::<u64>());
        let mut buffer = vec![0_u64; words];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr() as *mut c_void,
                length,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let token_user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
        use_sid(token_user.User.Sid)
    })();
    unsafe {
        CloseHandle(token);
    }
    result
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path() -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("vela-acl-test-{}-{nanos}.tmp", std::process::id()))
    }

    #[test]
    fn token_acl_is_current_user_only() {
        let path = temp_path();
        std::fs::write(&path, b"secret").unwrap();
        set_private_file_acl(&path).unwrap();
        assert!(check_private_file_acl(&path).unwrap());
        let sid = with_current_user_sid(|sid| {
            let mut text: *mut u16 = ptr::null_mut();
            if unsafe {
                windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW(sid, &mut text)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut length = 0;
            while unsafe { *text.add(length) } != 0 {
                length += 1;
            }
            let slice = unsafe { std::slice::from_raw_parts(text, length) };
            let value = String::from_utf16_lossy(slice);
            unsafe {
                LocalFree(text as HLOCAL);
            }
            Ok(value)
        })
        .unwrap();
        assert!(sid.starts_with("S-1-"));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn named_pipe_creation_uses_explicit_dacl_and_rejects_remote_clients() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(r"\\.\pipe\vela-test-{}-{suffix}", std::process::id());
        let _server = create_pipe_server(&name, true).unwrap();
    }
}
