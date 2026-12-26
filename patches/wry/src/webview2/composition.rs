// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;
use std::collections::HashMap;
use windows::Win32::{
  Graphics::DirectComposition::*,
  UI::Input::{KeyboardAndMouse::*, Pointer::*},
};

type Controller = ICoreWebView2CompositionController;
struct Host {
  id: String,
  controller: Controller,
  env: ICoreWebView2Environment3,
  _target: IDCompositionTarget,
  _root: IDCompositionVisual,
  _web: IDCompositionVisual,
  visual: Option<WindowsPreviewVisual>,
}
thread_local! {
  static ENABLED: RefCell<HashSet<String>> = RefCell::default();
  static HOSTS: RefCell<HashMap<isize, Host>> = RefCell::default();
}

/// Opt in before constructing this WebView on the UI thread.
pub fn enable_windows_composition_preview(id: &str) {
  ENABLED.with_borrow_mut(|ids| ids.insert(id.into()));
}

/// Transfer the lower visual once, on the creating UI thread.
pub fn take_windows_preview_visual(id: &str) -> Option<WindowsPreviewVisual> {
  HOSTS.with_borrow_mut(|hosts| hosts.values_mut().find(|h| h.id == id)?.visual.take())
}

/// Owns references to the free-threaded DirectComposition objects only.
pub struct WindowsPreviewVisual {
  host: HWND,
  visual: IDCompositionVisual,
  device: IDCompositionDevice,
}
// DirectComposition supports calls from any thread. HWND is used only as
// an opaque identifier. The apartment-bound WebView remains in HOSTS.
unsafe impl Send for WindowsPreviewVisual {}
impl WindowsPreviewVisual {
  /// Borrowed pointer. The surface must retain its own reference.
  pub fn as_raw(&self) -> *mut std::ffi::c_void {
    self.visual.as_raw()
  }
  /// WRY_WEBVIEW child HWND.
  pub fn hwnd(&self) -> isize {
    self.host.0 as _
  }
  /// Publish a swap chain attached by the renderer.
  pub fn commit(&self) -> windows::core::Result<()> {
    unsafe { self.device.Commit() }
  }
  /// Detach before releasing the swap chain.
  pub fn clear(&self) {
    unsafe {
      let _ = self.visual.SetContent(None);
    }
    let _ = self.commit();
  }
}

pub(super) fn create(
  id: &str,
  hwnd: HWND,
  env: &ICoreWebView2Environment,
  private: bool,
  profile: Option<&str>,
) -> Option<ICoreWebView2Controller> {
  if private || profile.is_some() || !ENABLED.with_borrow(|ids| ids.contains(id)) {
    return None;
  }
  std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(id, hwnd, env)))
    .ok()?
    .ok()
}

fn build(id: &str, hwnd: HWND, env: &ICoreWebView2Environment) -> Result<ICoreWebView2Controller> {
  unsafe {
    let env = env.cast::<ICoreWebView2Environment3>()?;
    let device: IDCompositionDevice = DCompositionCreateDevice(None)?;
    let target = device.CreateTargetForHwnd(hwnd, true)?;
    let root = device.CreateVisual()?;
    let visual = device.CreateVisual()?;
    let web = device.CreateVisual()?;
    root.AddVisual(&visual, false, None)?;
    root.AddVisual(&web, true, &visual)?;
    target.SetRoot(&root)?;
    let (tx, rx) = mpsc::channel();
    let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
      move |hr, controller| {
        tx.send(hr.and_then(|_| controller.ok_or_else(|| E_POINTER.into())))
          .map_err(|_| E_UNEXPECTED.into())
      },
    ));
    env.CreateCoreWebView2CompositionController(hwnd, &handler)?;
    let controller = webview2_com::wait_with_pump(rx)??;
    let base = controller.cast::<ICoreWebView2Controller>()?;
    if let Err(e) = (|| -> Result<()> {
      set_background_color(&base, (0, 0, 0, 0))?;
      controller.SetRootVisualTarget(&web)?;
      device.Commit()?;
      Ok(())
    })() {
      let _ = base.Close();
      return Err(e);
    }
    HOSTS.with_borrow_mut(|hosts| {
      hosts.insert(
        hwnd.0 as _,
        Host {
          id: id.into(),
          controller,
          env,
          _target: target,
          _root: root,
          _web: web,
          visual: Some(WindowsPreviewVisual {
            host: hwnd,
            visual,
            device,
          }),
        },
      )
    });
    Ok(base)
  }
}

pub(super) fn input(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
  const LEAVE: u32 = 0x2a3;
  let key = hwnd.0 as isize;
  if msg == WM_NCDESTROY {
    drop(HOSTS.with_borrow_mut(|h| h.remove(&key)));
    return None;
  }
  if !matches!(
    msg,
    WM_MOUSEMOVE
      ..=WM_MOUSEHWHEEL
        | LEAVE
        | WM_SETFOCUS
        | WM_SETCURSOR
        | WM_POINTERDOWN
        | WM_POINTERUP
        | WM_POINTERUPDATE
        | WM_POINTERENTER
        | WM_POINTERLEAVE
  ) {
    return None;
  }
  // Release the borrow before any reentrant Win32/COM calls.
  let (c, env) =
    HOSTS.with_borrow(|h| h.get(&key).map(|h| (h.controller.clone(), h.env.clone())))?;
  unsafe {
    let focus = || {
      if let Ok(base) = c.cast::<ICoreWebView2Controller>() {
        // WebView2 routes keyboard and IME input itself once focused.
        let _ = base.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
      }
    };
    match msg {
      WM_SETFOCUS => focus(),
      WM_SETCURSOR => {
        let mut cursor = HCURSOR::default();
        c.Cursor(&mut cursor).ok()?;
        SetCursor(Some(cursor));
        return Some(LRESULT(1));
      }
      WM_POINTERDOWN | WM_POINTERUP | WM_POINTERUPDATE | WM_POINTERENTER | WM_POINTERLEAVE => {
        let mut p = POINTER_INFO::default();
        GetPointerInfo(w.0 as u16 as u32, &mut p).ok()?;
        if p.pointerType == PT_MOUSE {
          return None;
        }
        if msg == WM_POINTERDOWN {
          focus();
        }
        let info = env.CreateCoreWebView2PointerInfo().ok()?;
        info.SetPointerKind(p.pointerType.0 as _).ok()?;
        info.SetPointerId(p.pointerId).ok()?;
        info.SetFrameId(p.frameId).ok()?;
        info.SetPointerFlags(p.pointerFlags.0).ok()?;
        let (mut device, mut display) = Default::default();
        if GetPointerDeviceRects(p.sourceDevice, &mut device, &mut display).is_ok() {
          info.SetPointerDeviceRect(device).ok()?;
          info.SetDisplayRect(display).ok()?;
        }
        let _ = ScreenToClient(hwnd, &mut p.ptPixelLocation);
        let _ = ScreenToClient(hwnd, &mut p.ptPixelLocationRaw);
        info.SetPixelLocation(p.ptPixelLocation).ok()?;
        info.SetPixelLocationRaw(p.ptPixelLocationRaw).ok()?;
        info.SetHimetricLocation(p.ptHimetricLocation).ok()?;
        info.SetHimetricLocationRaw(p.ptHimetricLocationRaw).ok()?;
        info.SetTime(p.dwTime).ok()?;
        info.SetKeyStates(p.dwKeyStates).ok()?;
        info.SetHistoryCount(p.historyCount).ok()?;
        info.SetPerformanceCount(p.PerformanceCount).ok()?;
        info.SetButtonChangeKind(p.ButtonChangeType.0).ok()?;
        c.SendPointerInput(COREWEBVIEW2_POINTER_EVENT_KIND(msg as _), &info)
          .ok()?;
      }
      _ => {
        let mut pt = POINT {
          x: l.0 as i16 as _,
          y: (l.0 >> 16) as i16 as _,
        };
        let keys = w.0 as u16;
        match msg {
          WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let _ = ScreenToClient(hwnd, &mut pt);
          }
          WM_MOUSEMOVE => {
            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
              cbSize: size_of::<TRACKMOUSEEVENT>() as _,
              dwFlags: TME_LEAVE,
              hwndTrack: hwnd,
              ..Default::default()
            });
          }
          WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_LBUTTONDBLCLK
          | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK | WM_XBUTTONDBLCLK => {
            focus();
            SetCapture(hwnd);
          }
          WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP
            if keys & 0x73 == 0 && GetCapture() == hwnd =>
          {
            let _ = ReleaseCapture();
          }
          _ => {}
        }
        c.SendMouseInput(
          COREWEBVIEW2_MOUSE_EVENT_KIND(msg as _),
          COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(keys as _),
          (w.0 >> 16) as i16 as i32 as u32,
          pt,
        )
        .ok()?;
      }
    }
  }
  Some(LRESULT(0))
}
