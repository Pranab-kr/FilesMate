//! Read-only access for both extraction and quarantine fingerprints.
//! Open each component against the previous directory handle. Checking only the
//! leaf would let a replaced ancestor redirect a scan through a link.

use std::fs::File;
use std::io;
use std::path::{Component, Path};

pub fn open(path: &Path) -> io::Result<File> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute path without traversal",
        ));
    }
    let file = open_components(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn open_components(path: &Path) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    let mut parent = File::options()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open("/")?;
    let mut parts = path.components().skip(1).peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        let name = CString::new(name.as_bytes())?;
        let flags = libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | if parts.peek().is_some() {
                libc::O_PATH | libc::O_DIRECTORY
            } else {
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY
            };
        // SAFETY: parent remains alive during openat and the C string is NUL-terminated.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned descriptor.
        parent = unsafe { File::from_raw_fd(fd) };
    }
    Ok(parent)
}

#[cfg(windows)]
fn open_components(path: &Path) -> io::Result<File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Prefix;
    use std::ptr;
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT,
        FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
    };
    use windows_sys::Win32::Foundation::{GENERIC_READ, RtlNtStatusToDosError, UNICODE_STRING};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::Kernel::OBJ_CASE_INSENSITIVE;

    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    if !matches!(
        prefix.kind(),
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _)
    ) || parts.next() != Some(Component::RootDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut root = std::path::PathBuf::from(prefix.as_os_str());
    root.push(r"\");
    let traverse = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let mut parent = File::options()
        .read(true)
        .access_mode(traverse)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)?;
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let mut wide: Vec<_> = name.encode_wide().collect();
        if wide.iter().any(|&c| matches!(c, 0 | 47 | 58 | 92)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let len = u16::try_from(wide.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
        let name = UNICODE_STRING {
            Length: len,
            MaximumLength: len,
            Buffer: wide.as_mut_ptr(),
        };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE as u32,
            SecurityDescriptor: ptr::null(),
            SecurityQualityOfService: ptr::null(),
        };
        let (access, kind) = if parts.peek().is_some() {
            (traverse, FILE_DIRECTORY_FILE)
        } else {
            (GENERIC_READ | SYNCHRONIZE, FILE_NON_DIRECTORY_FILE)
        };
        let mut handle = ptr::null_mut();
        // SAFETY: The directory handle, filename buffer, attributes and output
        // storage remain live until this synchronous call returns.
        let status = unsafe {
            let mut iosb: IO_STATUS_BLOCK = std::mem::zeroed();
            NtOpenFile(
                &mut handle,
                access,
                &attrs,
                &mut iosb,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        if status < 0 {
            // SAFETY: NtOpenFile returned this NTSTATUS.
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(status) } as i32,
            ));
        }
        // SAFETY: successful NtOpenFile returned a new handle owned by this File.
        parent = unsafe { File::from_raw_handle(handle) };
        if parent.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "reparse point in input path",
            ));
        }
    }
    Ok(parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_regular_files_and_rejects_traversal_and_directories() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("résumé.txt");
        std::fs::write(&path, "sample").unwrap();
        assert_eq!(open(&path).unwrap().metadata().unwrap().len(), 6);
        assert!(open(root.path()).is_err());
        assert!(open(&root.path().join("nested/../résumé.txt")).is_err());
        assert!(open(Path::new("relative")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_links_in_any_component() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("regular"), "sample").unwrap();
        symlink(root, root.join("alias")).unwrap();
        symlink(root.join("regular"), root.join("link")).unwrap();
        assert!(open(&root.join("alias/regular")).is_err());
        assert!(open(&root.join("link")).is_err());
    }
}
