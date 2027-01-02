//! Small Win32 boundary for private state and worker access. No raw handles or ACL pointers leave this crate.
#![cfg(windows)]

use anyhow::{Result, ensure};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{SystemServices::ACCESS_ALLOWED_ACE_TYPE, Threading::*},
};

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide(path: &Path) -> Result<Vec<u16>> {
    let mut text: Vec<_> = path.as_os_str().encode_wide().collect();
    ensure!(!text.contains(&0), "invalid path");
    text.push(0);
    Ok(text)
}

fn info(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut data = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file owns a live handle and data is writable for the whole call.
    unsafe {
        ensure!(
            GetFileType(file.as_raw_handle()) == FILE_TYPE_DISK,
            "expected disk file"
        );
        check(GetFileInformationByHandle(file.as_raw_handle(), &mut data))?;
    }
    ensure!(
        data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "reparse point"
    );
    ensure!(
        data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 || data.nNumberOfLinks == 1,
        "hard link"
    );
    Ok(data)
}

pub fn identity(file: &File) -> Result<(u32, u32, u32)> {
    let data = info(file)?;
    Ok((
        data.dwVolumeSerialNumber,
        data.nFileIndexHigh,
        data.nFileIndexLow,
    ))
}

pub fn location(file: &File) -> Result<PathBuf> {
    let mut buf = vec![0u16; 32768];
    // SAFETY: buf has the indicated number of UTF-16 code units.
    let len = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    ensure!(len > 0 && len < buf.len(), "unresolved handle");
    Ok(OsString::from_wide(&buf[..len]).into())
}

/// Available and total bytes on the pinned workspace volume for this user.
pub fn disk_space(directory: &File) -> Result<(u64, u64)> {
    let path = wide(&location(directory)?)?;
    let (mut free, mut total) = (0, 0);
    // SAFETY: the pinned directory path is NUL-terminated and both output
    // pointers are live and writable throughout this synchronous call.
    unsafe {
        check(GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            &mut total,
            null_mut(),
        ))?;
    }
    Ok((free, total))
}

fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    info(&file)?;
    Ok(file)
}

/// Pin each ancestor against deletion/rename for the lifetime of the root.
/// Accept only absolute local drive paths, never UNC shares or device paths.
pub fn pin(path: &Path) -> Result<Vec<File>> {
    use std::path::{Component, Prefix};
    let path = std::path::absolute(path)?;
    ensure!(
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
        "local drive required"
    );
    let mut parents: Vec<_> = path.ancestors().collect();
    let drive = wide(parents.pop().unwrap())?;
    // SAFETY: drive is terminated and lives until the call returns.
    ensure!(
        unsafe { GetDriveTypeW(drive.as_ptr()) } == 3,
        "fixed local drive required"
    );
    ensure!(!parents.is_empty(), "cannot share a drive");
    parents
        .into_iter()
        .rev()
        .map(|p| {
            let file = open(p)?;
            ensure!(file.metadata()?.is_dir(), "expected directory");
            Ok(file)
        })
        .collect()
}

/// Hold the parent open until the child is pinned. Require the exact long
/// name to prevent a short-name alias from bypassing the protected-name filter.
pub fn child(parent: &File, name: &str) -> Result<File> {
    ensure!(
        !name.is_empty() && !name.ends_with([' ', '.']) && !name.contains(['/', '\\', ':', '\0']),
        "invalid component"
    );
    let path = location(parent)?.join(name);
    let file = open(&path)?;
    ensure!(location(&file)? == path, "unexpected file name");
    Ok(file)
}

struct Local(HANDLE);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: Local owns one LocalAlloc allocation from a Win32 security API.
        unsafe {
            LocalFree(self.0);
        }
    }
}

struct User(Vec<usize>);
impl User {
    fn current() -> Result<Self> {
        let mut raw = null_mut();
        let mut size = 0;
        // SAFETY: own the token after successful creation. TOKEN_USER and
        // its variable-sized SID stay in one pointer-aligned, owned buffer.
        unsafe {
            check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw))?;
            let token = OwnedHandle::from_raw_handle(raw);
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
            ensure!(size as usize >= size_of::<TOKEN_USER>(), "no token user");
            let mut buf = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
            check(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buf.as_mut_ptr().cast(),
                size,
                &mut size,
            ))?;
            Ok(User(buf))
        }
    }
    fn sid(&self) -> PSID {
        // SAFETY: only current() constructs a User and the buffer never moves.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
    fn sid_string(&self) -> Result<String> {
        let mut text = null_mut();
        // SAFETY: the conversion returns an owned, NUL-terminated LocalAlloc buffer.
        unsafe {
            check(ConvertSidToStringSidW(self.sid(), &mut text))?;
            let _guard = Local(text.cast());
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            Ok(String::from_utf16(std::slice::from_raw_parts(text, len))?)
        }
    }
    fn descriptor(&self, inherit: bool) -> Result<Local> {
        let sid = self.sid_string()?;
        let mut descriptor = null_mut();
        // SAFETY: the conversion reads the terminated spec and returns an owned LocalAlloc buffer.
        unsafe {
            let flags = if inherit { "OICI" } else { "" };
            let spec = wide(Path::new(&format!("O:{sid}D:P(A;{flags};FA;;;{sid})")))?;
            check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                spec.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ))?;
        }
        Ok(Local(descriptor))
    }
}

pub fn current_sid() -> Result<String> {
    User::current()?.sid_string()
}

fn attributes(sd: &Local) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    }
}

fn verify_private(file: &File) -> Result<()> {
    info(file)?;
    let user = User::current()?;
    let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
    // SAFETY: the OS supplies an owned security descriptor and pointers into
    // it. Retain it while reading the owner and the single allowed ACE.
    unsafe {
        let error = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        );
        ensure!(error == 0, "cannot inspect permissions");
        let _guard = Local(sd);
        ensure!(
            !owner.is_null()
                && EqualSid(user.sid(), owner) != 0
                && !acl.is_null()
                && (*acl).AceCount == 1,
            "expected owner-only permissions"
        );
        let mut ptr = null_mut();
        check(GetAce(acl, 0, &mut ptr))?;
        ensure!(
            (*ptr.cast::<ACE_HEADER>()).AceType as u32 == ACCESS_ALLOWED_ACE_TYPE,
            "expected allow entry"
        );
        let ace = &*ptr.cast::<ACCESS_ALLOWED_ACE>();
        ensure!(
            EqualSid(
                user.sid(),
                std::ptr::addr_of!(ace.SidStart).cast_mut().cast()
            ) != 0,
            "unexpected trustee"
        );
        if file.metadata()?.is_dir() {
            let flags = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
            ensure!(
                ace.Header.AceFlags as u32 & flags == flags,
                "children must inherit permissions"
            );
        }
    }
    Ok(())
}

pub fn private_dir(path: &Path) -> Result<PathBuf> {
    if !path.try_exists()? {
        let sd = User::current()?.descriptor(true)?;
        let name = wide(path)?;
        // SAFETY: path and descriptor outlive directory creation.
        let created = unsafe { check(CreateDirectoryW(name.as_ptr(), &attributes(&sd))) };
        // Concurrent setup can create the directory after try_exists. Pin
        // and verify the winning directory just as for an existing path.
        if let Err(err) = created
            && err.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(err.into());
        }
    }
    let pinned = pin(path)?;
    let dir = pinned.last().unwrap();
    verify_private(dir)?;
    location(dir)
}

/// Explicitly set both owner and DACL at creation. The default owner of
/// files created with an elevated token can be the Administrators group.
pub fn write_private(path: &Path, exclusive: bool) -> Result<File> {
    let sd = User::current()?.descriptor(false)?;
    let name = wide(path)?;
    // SAFETY: both inputs outlive CreateFileW. Take ownership of the new
    // handle only on success, including when validating an existing lock.
    let file = unsafe {
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attributes(&sd),
            if exclusive { CREATE_NEW } else { OPEN_ALWAYS },
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        File::from_raw_handle(handle)
    };
    verify_private(&file)?;
    Ok(file)
}

pub fn read_private(path: &Path) -> Result<File> {
    let f = open(path)?;
    ensure!(f.metadata()?.is_file(), "expected file");
    verify_private(&f)?;
    Ok(f)
}

#[cfg(feature = "tokio")]
pub fn pipe(name: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let sd = User::current()?.descriptor(false)?;
    let mut attrs = attributes(&sd);
    // SAFETY: Tokio consumes the security attributes synchronously in CreateNamedPipeW.
    Ok(unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, std::ptr::from_mut(&mut attrs).cast())?
    })
}

/// The caller holds the returned job until the command finishes or its
/// lease ends. Never send user input to the process before assignment.
pub fn command_job(child: &std::process::Child) -> Result<OwnedHandle> {
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: the unnamed job transfers ownership to OwnedHandle. Both
    // process and job handles stay alive throughout assignment. The kernel
    // copies the exact-sized limits structure during SetInformation.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ))?;
        check(AssignProcessToJobObject(raw, child.as_raw_handle()))?;
        Ok(job)
    }
}
