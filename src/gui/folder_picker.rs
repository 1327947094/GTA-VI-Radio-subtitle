//! Native "choose a folder" dialog for the resource-directory buttons.
//!
//! Uses the classic Shell folder browser (`SHBrowseForFolderW`), which has no
//! extra crate dependencies and works on every Windows 10/11 desktop without
//! the WinRT async plumbing of the newer picker.

use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
    SHGetPathFromIDListW,
};
use windows::core::{PCWSTR, PWSTR};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn pick_archives(owner: HWND) -> Option<Vec<PathBuf>> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        Common::COMDLG_FILTERSPEC, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
        FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::w;
    unsafe {
        let owned = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let result = (|| -> windows::core::Result<Vec<PathBuf>> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(
                dialog.GetOptions()?
                    | FOS_ALLOWMULTISELECT
                    | FOS_FILEMUSTEXIST
                    | FOS_FORCEFILESYSTEM,
            )?;
            dialog.SetTitle(w!("选择 GameSub 资源压缩包（可多选）"))?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("资源压缩包 (*.zip)"),
                pszSpec: w!("*.zip"),
            }])?;
            dialog.Show(Some(owner))?;
            let items = dialog.GetResults()?;
            let mut paths = Vec::new();
            for index in 0..items.GetCount()? {
                let path = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                paths.push(PathBuf::from(std::ffi::OsString::from_wide(path.as_wide())));
                CoTaskMemFree(Some(path.0.cast()));
            }
            Ok(paths)
        })();
        if owned {
            CoUninitialize();
        }
        result.ok()
    }
}

/// Show the modal folder chooser. Returns `None` on cancel/error.
pub fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    let title_w = wide(title);
    let com_owned =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() };
    let mut display = [0u16; 260];
    let bi = BROWSEINFOW {
        hwndOwner: owner,
        pidlRoot: null_mut(),
        pszDisplayName: PWSTR(display.as_mut_ptr()),
        lpszTitle: PCWSTR(title_w.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX,
        lpfn: None,
        lParam: LPARAM(0),
        iImage: 0,
    };
    let mut picked = None;
    unsafe {
        let pidl = SHBrowseForFolderW(&bi);
        if !pidl.is_null() {
            let mut path = [0u16; 260];
            if SHGetPathFromIDListW(pidl, &mut path).as_bool() {
                let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                if len > 0 {
                    picked = Some(PathBuf::from(String::from_utf16_lossy(&path[..len])));
                }
            }
            CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
        }
        if com_owned {
            CoUninitialize();
        }
    }
    picked
}
