use std::path::Path;

#[cfg(windows)]
fn win_error(context: &str, error: windows::core::Error) -> String {
    format!(
        "{context}: HRESULT=0x{:08X}; {}",
        error.code().0 as u32,
        error.message()
    )
}

/// Registers a completed download with Windows Attachment Manager.
/// Save() can invoke registered antivirus/trust services and attach Mark of the Web.
/// Success means Windows completed processing, not a guarantee that a file is harmless.
#[cfg(windows)]
pub(crate) fn register_download(path: &Path, source: &str) -> Result<(), String> {
    use windows::{
        core::HSTRING,
        Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        Win32::UI::Shell::{AttachmentServices, IAttachmentExecute},
    };

    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if init.is_err() {
        return Err(format!(
            "COM initialization failed: HRESULT=0x{:08X}",
            init.0 as u32
        ));
    }

    struct ComUninit;
    impl Drop for ComUninit {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    let _com = ComUninit;

    let attachment: IAttachmentExecute =
        unsafe { CoCreateInstance(&AttachmentServices, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| win_error("Attachment Manager unavailable", e))?;

    let local_path = HSTRING::from(path.to_string_lossy().as_ref());
    let file_name = HSTRING::from(
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .as_ref(),
    );
    let source_url = HSTRING::from(source);

    unsafe {
        attachment
            .SetLocalPath(&local_path)
            .map_err(|e| win_error("IAttachmentExecute::SetLocalPath failed", e))?;
        attachment
            .SetFileName(&file_name)
            .map_err(|e| win_error("IAttachmentExecute::SetFileName failed", e))?;
        attachment
            .SetSource(&source_url)
            .map_err(|e| win_error("IAttachmentExecute::SetSource failed", e))?;
        attachment
            .Save()
            .map_err(|e| win_error("IAttachmentExecute::Save failed", e))?;
    }

    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("download disappeared during system processing: {e}"))?;
    if metadata.len() == 0 {
        return Err("download is empty after system processing".into());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn register_download(_path: &Path, _source: &str) -> Result<(), String> {
    Err("Windows Attachment Manager is unavailable on this platform".into())
}
