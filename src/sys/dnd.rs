//! OLE drop target: files dragged from Explorer hover the card, then get
//! recycled when released.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use std::mem::ManuallyDrop;

use windows::core::{implement, w, Result};
use windows::Win32::Foundation::{
    BOOL, DV_E_FORMATETC, E_INVALIDARG, E_NOTIMPL, HGLOBAL, HWND, POINT, POINTL, S_OK,
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
};
use windows::Win32::System::Com::{
    IDataObject, IDataObject_Impl, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0,
    TYMED_HGLOBAL, DATADIR_GET,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, ReleaseStgMedium,
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{
    DragQueryFileW, SHCreateStdEnumFmtEtc, DROPFILES, HDROP,
};

use crate::sys::win::post;

pub const WM_DND_UPDATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 5;

#[derive(Default)]
pub struct DropShared {
    /// Files currently hovering over the card (empty = not hovering).
    pub hovering: Vec<PathBuf>,
    /// Filled on drop; the UI takes it and starts recycling.
    pub dropped: Option<Vec<PathBuf>>,
    /// Whether the current drag comes from our own shelf OLE source (it only
    /// allows DROPEFFECT_MOVE, so the drop target must answer with MOVE).
    pub own_source: bool,
}

/// Private clipboard format identifying drags started by `drag_files_move`.
fn own_format() -> u16 {
    use std::sync::OnceLock;
    static FMT: OnceLock<u16> = OnceLock::new();
    *FMT.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("GlassHome.ShelfDrag")) } as u16)
}

fn is_own_source(data: &IDataObject) -> bool {
    let fmt = FORMATETC {
        cfFormat: own_format(),
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe { data.QueryGetData(&fmt).is_ok() }
}

pub type DropState = Arc<Mutex<DropShared>>;

/// Creates an empty shared drop state for one window.
pub fn new_state() -> DropState {
    Arc::new(Mutex::new(DropShared::default()))
}

#[implement(IDropTarget)]
struct DropTarget {
    shared: DropState,
    hwnd: isize,
}

impl DropTarget {
    fn update_hover(&self, data: Option<&IDataObject>) -> bool {
        let paths = data.map(extract_paths).unwrap_or_default();
        let ok = !paths.is_empty();
        let own = data.is_some_and(is_own_source);
        if let Ok(mut s) = self.shared.lock() {
            s.hovering = if ok { paths } else { Vec::new() };
            s.own_source = ok && own;
        }
        post(HWND(self.hwnd as *mut _), WM_DND_UPDATE, 0, 0);
        ok
    }

    fn effect(&self, ok: bool) -> DROPEFFECT {
        if !ok {
            return DROPEFFECT_NONE;
        }
        if self.shared.lock().map(|s| s.own_source).unwrap_or(false) {
            DROPEFFECT_MOVE
        } else {
            DROPEFFECT_COPY
        }
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let ok = self.update_hover(pdataobj);
        unsafe {
            if !effect.is_null() {
                *effect = self.effect(ok);
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        unsafe {
            if !effect.is_null() {
                *effect = self.effect(true);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if let Ok(mut s) = self.shared.lock() {
            s.hovering.clear();
            s.own_source = false;
        }
        post(HWND(self.hwnd as *mut _), WM_DND_UPDATE, 0, 0);
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let paths = pdataobj.map(extract_paths).unwrap_or_default();
        let own = pdataobj.is_some_and(is_own_source);
        if let Ok(mut s) = self.shared.lock() {
            s.hovering.clear();
            s.own_source = false;
            if !paths.is_empty() {
                s.dropped = Some(paths);
            }
        }
        unsafe {
            if !effect.is_null() {
                *effect = if own { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
            }
        }
        post(HWND(self.hwnd as *mut _), WM_DND_UPDATE, 0, 0);
        Ok(())
    }
}

/// Registers the drop target for `hwnd` using a caller-owned shared state
/// (call `OleInitialize` first). Both the card and the dock register one.
pub fn register(hwnd: HWND, shared: DropState) -> Option<IDropTarget> {
    let target: IDropTarget = DropTarget {
        shared,
        hwnd: hwnd.0 as isize,
    }
    .into();
    match unsafe { windows::Win32::System::Ole::RegisterDragDrop(hwnd, &target) } {
        Ok(()) => Some(target),
        Err(_) => None,
    }
}

fn extract_paths(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut medium: STGMEDIUM = match unsafe { data.GetData(&fmt) } {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    unsafe {
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len + 1];
            let copied = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
            if copied > 0 {
                out.push(PathBuf::from(String::from_utf16_lossy(&buf[..copied])));
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

/// Sums file sizes (directories count as 0) for the hover hint.
pub fn total_size(paths: &[PathBuf]) -> u64 {
    paths
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

// ---------------------------------------------------------------------------
// OLE drag source: drag files out of a shelf widget to Explorer / desktop.
// ---------------------------------------------------------------------------

fn alloc_hglobal(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()).ok()?;
        let ptr = GlobalLock(h) as *mut u8;
        if ptr.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

fn hdrop_medium(paths: &[PathBuf]) -> Option<STGMEDIUM> {
    let header = std::mem::size_of::<DROPFILES>();
    let mut words: Vec<u16> = Vec::new();
    for p in paths {
        words.extend(p.to_string_lossy().encode_utf16());
        words.push(0);
    }
    words.push(0);
    let total = header + words.len() * 2;
    let mut bytes = vec![0u8; total];
    unsafe {
        let df = DROPFILES {
            pFiles: header as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: BOOL(0),
            fWide: BOOL(1),
        };
        std::ptr::write(bytes.as_mut_ptr() as *mut DROPFILES, df);
        let dst = bytes.as_mut_ptr().add(header) as *mut u16;
        std::ptr::copy_nonoverlapping(words.as_ptr(), dst, words.len());
    }
    let h = alloc_hglobal(&bytes)?;
    Some(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: h },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

fn effect_medium() -> Option<STGMEDIUM> {
    let bytes = DROPEFFECT_MOVE.0.to_le_bytes();
    let h = alloc_hglobal(&bytes)?;
    Some(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: h },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

fn hglobal_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn effect_format(fmt: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: fmt,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

#[implement(IDataObject)]
struct FileData {
    paths: Vec<PathBuf>,
    effect_fmt: u16,
    own_fmt: u16,
}

impl IDataObject_Impl for FileData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let fmt = unsafe { *pformatetcin };
        let medium = if fmt.cfFormat == CF_HDROP.0 {
            hdrop_medium(&self.paths)
        } else if fmt.cfFormat == self.effect_fmt {
            effect_medium()
        } else if fmt.cfFormat == self.own_fmt {
            alloc_hglobal(&[1u8]).map(|h| STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        } else {
            None
        };
        medium.ok_or_else(|| windows::core::Error::from(DV_E_FORMATETC))
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> windows::core::HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        let fmt = unsafe { *pformatetc };
        if (fmt.cfFormat == CF_HDROP.0
            || fmt.cfFormat == self.effect_fmt
            || fmt.cfFormat == self.own_fmt)
            && (fmt.tymed & TYMED_HGLOBAL.0 as u32) != 0
        {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        _pformatetcout: *mut FORMATETC,
    ) -> windows::core::HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<windows::Win32::System::Com::IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let fmts = [
            hglobal_format(),
            effect_format(self.effect_fmt),
            effect_format(self.own_fmt),
        ];
        unsafe { SHCreateStdEnumFmtEtc(&fmts) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Option<&windows::Win32::System::Com::IAdviseSink>,
    ) -> Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> Result<windows::Win32::System::Com::IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IDropSource)]
struct FileDragSource;

impl IDropSource_Impl for FileDragSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> windows::core::HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> windows::core::HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Starts an OLE drag of `paths` with CF_HDROP and a MOVE drop effect, so
/// dropping on the desktop or an Explorer folder moves the files there.
/// Blocks until the drag finishes (OLE pumps messages internally).
pub fn drag_files_move(paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let effect_fmt = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
    let data: IDataObject = FileData {
        paths: paths.to_vec(),
        effect_fmt,
        own_fmt: own_format(),
    }
    .into();
    let source: IDropSource = FileDragSource.into();
    let mut effect = DROPEFFECT_NONE;
    unsafe {
        let _ = DoDragDrop(&data, &source, DROPEFFECT_MOVE, &mut effect);
    }
    effect == DROPEFFECT_MOVE
}
