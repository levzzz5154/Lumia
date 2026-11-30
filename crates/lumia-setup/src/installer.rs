use std::{
    ffi::OsString,
    fs,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf, Prefix},
    process::Command,
    ptr,
};

use anyhow::{bail, Context as _};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::{
        SystemInformation::GetSystemDirectoryW,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};
use winreg::{enums::HKEY_CURRENT_USER, RegKey};

use crate::legacy;

const INSTALLER_KEY: &str = "Software\\Lumia\\Installer";

pub(crate) fn msiexec_path() -> anyhow::Result<PathBuf> {
    if let Some(system_dir) = system_directory() {
        return Ok(system_dir.join("msiexec.exe"));
    }
    let system_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .context("locate Windows System32 directory")?;
    Ok(PathBuf::from(system_root)
        .join("System32")
        .join("msiexec.exe"))
}

fn system_directory() -> Option<PathBuf> {
    let mut buffer = vec![0u16; 260];
    // SAFETY: `buffer` is writable for `buffer.len()` UTF-16 code units.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 {
        return None;
    }
    if len >= buffer.len() {
        buffer.resize(len + 1, 0);
        // SAFETY: `buffer` has been resized to hold the reported length + NUL.
        let retry =
            unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if retry == 0 || retry >= buffer.len() {
            return None;
        }
        return Some(PathBuf::from(OsString::from_wide(&buffer[..retry])));
    }
    Some(PathBuf::from(OsString::from_wide(&buffer[..len])))
}

pub(crate) fn install(msi_path: &Path) -> anyhow::Result<()> {
    let msiexec = msiexec_path()?;
    let status = Command::new(&msiexec)
        .arg("/i")
        .arg(msi_path)
        .arg("/norestart")
        .status()
        .context("start Windows Installer")?;
    accept_installer_status(status.code(), "install Lumia")
}

pub(crate) fn repair_file_associations() -> anyhow::Result<()> {
    let install_dir = installed_directory()?;
    let executable = validate_installed_executable(&install_dir)?;
    let status = Command::new(&executable)
        .arg("--repair-file-associations")
        .status()
        .context("start Lumia's file-association repair")?;
    if status.success() {
        Ok(())
    } else {
        bail!(
            "Lumia's file-association repair returned exit code {}",
            status.code().unwrap_or(-1)
        )
    }
}

fn installed_directory() -> anyhow::Result<PathBuf> {
    if let Some(msi_dir) = legacy::installed_per_user_directory() {
        if is_local_disk_path(&msi_dir) {
            return Ok(msi_dir);
        }
    }
    // Never follow HKCU-pointed paths when running elevated; even non-elevated,
    // require the HKCU hint to stay inside an expected local install root.
    if !is_process_elevated() {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) = hkcu.open_subkey(INSTALLER_KEY) {
            if let Ok(value) = key.get_value::<String, _>("LastInstallDir") {
                let candidate = PathBuf::from(value);
                if is_expected_hkcu_install_dir(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    let local_app_data = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(local_app_data).join("Programs").join("Lumia"))
}

fn validate_installed_executable(install_dir: &Path) -> anyhow::Result<PathBuf> {
    if !is_local_disk_path(install_dir) {
        bail!("the installed Lumia directory is not a valid local path");
    }
    let dir_meta =
        fs::symlink_metadata(install_dir).context("inspect the installed Lumia directory")?;
    if !dir_meta.file_type().is_dir()
        || dir_meta.file_type().is_symlink()
        || (dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        bail!("the installed Lumia directory is invalid or a reparse point");
    }
    let executable = install_dir.join("lumia-app.exe");
    let exe_meta = fs::symlink_metadata(&executable)
        .context("the installed Lumia executable was not found")?;
    if !exe_meta.file_type().is_file()
        || exe_meta.file_type().is_symlink()
        || (exe_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        bail!("the installed Lumia executable is not a regular file");
    }
    let canonical_dir =
        fs::canonicalize(install_dir).context("canonicalize the installed Lumia directory")?;
    let canonical_exe =
        fs::canonicalize(&executable).context("canonicalize the installed Lumia executable")?;
    if canonical_exe.parent() != Some(canonical_dir.as_path())
        || !canonical_exe
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("lumia-app.exe"))
    {
        bail!("the installed Lumia executable resolves outside its install directory");
    }
    Ok(canonical_exe
        .to_str()
        .and_then(|path| path.strip_prefix(r"\\?\"))
        .map(PathBuf::from)
        .unwrap_or(canonical_exe))
}

fn is_local_disk_path(path: &Path) -> bool {
    if path.as_os_str().is_empty()
        || !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    )
}

fn is_expected_hkcu_install_dir(path: &Path) -> bool {
    if !is_local_disk_path(path) {
        return false;
    }
    [
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("ProgramFiles"),
        std::env::var_os("ProgramFiles(x86)"),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::from)
    .any(|root| legacy::path_starts_with_case_insensitive(path, &root))
}

fn is_process_elevated() -> bool {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: querying our own process token with `TOKEN_QUERY`.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        // Fail closed: treat unknown elevation state as elevated so HKCU
        // paths are not trusted blindly.
        return true;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len = 0u32;
    // SAFETY: `elevation` is a valid writable `TOKEN_ELEVATION` buffer.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast::<core::ffi::c_void>(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned_len,
        )
    };
    // SAFETY: `token` was opened by `OpenProcessToken` above.
    unsafe { CloseHandle(token) };
    ok == 0 || elevation.TokenIsElevated != 0
}

pub(crate) fn accept_installer_status(code: Option<i32>, action: &str) -> anyhow::Result<()> {
    match code {
        Some(0 | 3010) => Ok(()),
        Some(1602) => bail!("{action} was cancelled"),
        Some(code) => bail!("Windows Installer could not {action} (exit code {code})"),
        None => bail!("Windows Installer terminated before it could {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_success_and_reboot_codes_are_accepted() {
        assert!(accept_installer_status(Some(0), "test").is_ok());
        assert!(accept_installer_status(Some(3010), "test").is_ok());
        assert!(accept_installer_status(Some(1603), "test").is_err());
    }

    #[test]
    fn rejects_unc_and_traversal_install_paths() {
        assert!(is_local_disk_path(Path::new(
            r"C:\Users\alice\AppData\Local\Programs\Lumia"
        )));
        assert!(!is_local_disk_path(Path::new(r"\\attacker\share\Lumia")));
        assert!(!is_local_disk_path(Path::new(r"C:\Programs\..\Evil")));
        assert!(!is_local_disk_path(Path::new(r"Programs\Lumia")));
    }
}
