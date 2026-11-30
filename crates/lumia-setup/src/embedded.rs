use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
    ptr, slice,
};

use anyhow::{bail, Context as _};
use windows_sys::Win32::System::LibraryLoader::{
    FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
};

const RT_RCDATA: *const u16 = 10usize as *const u16;

pub(crate) struct ExtractedMsi {
    directory: PathBuf,
    path: PathBuf,
}

impl ExtractedMsi {
    pub(crate) fn extract(resource_id: u16, file_name: &str) -> anyhow::Result<Self> {
        validate_file_name(file_name)?;
        let bytes = embedded_resource(resource_id)?;
        let directory = std::env::temp_dir().join(format!("LumiaSetup-{}", uuid::Uuid::now_v7()));
        // Require creating a fresh exclusive directory so a pre-planted
        // symlink or reparse point at a predictable path fails closed.
        fs::create_dir(&directory).context("create the Setup temporary directory")?;
        let path = directory.join(file_name);
        let write_result = (|| -> anyhow::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .context("create the embedded Lumia MSI file")?;
            file.write_all(bytes)
                .context("extract the embedded Lumia MSI")?;
            file.sync_all().context("flush the embedded Lumia MSI")?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_dir_all(&directory);
            return Err(error);
        }
        Ok(Self { directory, path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ExtractedMsi {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn validate_file_name(file_name: &str) -> anyhow::Result<()> {
    let mut components = Path::new(file_name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => bail!("invalid embedded MSI file name"),
    }
}

fn embedded_resource(resource_id: u16) -> anyhow::Result<&'static [u8]> {
    let module = unsafe { GetModuleHandleW(ptr::null()) };
    if module.is_null() {
        bail!("locate the Setup executable module");
    }
    let resource = unsafe { FindResourceW(module, resource_id as usize as *const u16, RT_RCDATA) };
    if resource.is_null() {
        bail!("the selected language MSI is not embedded in this Setup executable");
    }
    let size = unsafe { SizeofResource(module, resource) };
    let loaded = unsafe { LoadResource(module, resource) };
    if size == 0 || loaded.is_null() {
        bail!("load the embedded Lumia MSI resource");
    }
    let data = unsafe { LockResource(loaded) };
    if data.is_null() {
        bail!("read the embedded Lumia MSI resource");
    }
    Ok(unsafe { slice::from_raw_parts(data.cast::<u8>(), size as usize) })
}
