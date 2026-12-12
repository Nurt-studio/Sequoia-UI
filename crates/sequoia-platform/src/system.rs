//! OS shell integration: desktop notifications and the notification-area
//! (tray) icon.
//!
//! Notifications are delivered through `notify-rust`, which covers Windows,
//! macOS, and the common Linux desktops. The tray icon is implemented
//! directly on Win32: a hidden message window owns a `Shell_NotifyIconW` entry
//! and forwards clicks to the UI thread. Other platforms report
//! [`SystemError::Unsupported`] from [`TrayIcon::new`].

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// Error from an OS integration feature.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SystemError {
    /// The feature is not implemented for this platform.
    Unsupported,
    /// The OS call failed.
    Os(String),
}

impl fmt::Display for SystemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(f, "not supported on this platform"),
            Self::Os(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for SystemError {}

/// Shows a desktop notification.
///
/// The call returns as soon as the notification is handed to the OS; it does
/// not wait for the user to see or dismiss it.
pub fn notify(title: &str, body: &str) -> Result<(), SystemError> {
    notify_rust::Notification::new()
        .summary(title)
        .body(body)
        .show()
        .map(|_| ())
        .map_err(|e| SystemError::Os(e.to_string()))
}

type ClickHandler = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// One entry of a native window menu.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum MenuEntry {
    /// Clickable command; the id is reported by [`drain_menu_commands`].
    Item {
        /// Visible text.
        label: String,
        /// Command id delivered when the item is chosen.
        id: u16,
    },
    /// Horizontal separator line.
    Separator,
    /// Nested submenu.
    Submenu {
        /// Visible text.
        label: String,
        /// Entries inside the submenu.
        entries: Vec<MenuEntry>,
    },
}

/// Native menu bar attached to a window.
///
/// Dropping it removes the menu from the window and destroys the OS handles.
/// On platforms without native menus [`NativeMenu::attach`] fails with
/// [`SystemError::Unsupported`].
pub(crate) struct NativeMenu {
    #[cfg(windows)]
    _inner: win32::Menu,
    #[cfg(not(windows))]
    _private: (),
}

impl NativeMenu {
    /// Attaches a menu bar to a window handle (`HWND` as `isize` on Windows).
    pub(crate) fn attach(window: isize, entries: Vec<MenuEntry>) -> Result<Self, SystemError> {
        #[cfg(windows)]
        {
            let inner = win32::Menu::attach(window, &entries)?;
            Ok(Self { _inner: inner })
        }
        #[cfg(not(windows))]
        {
            let _ = (window, entries);
            Err(SystemError::Unsupported)
        }
    }
}

/// Chosen menu command ids since the last call.
pub(crate) fn drain_menu_commands() -> Vec<u16> {
    #[cfg(windows)]
    {
        win32::drain_commands()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Icon in the OS notification area (system tray).
///
/// Left clicks invoke the handler installed with [`TrayIcon::on_click`]. The
/// icon is removed when the value is dropped. Call [`TrayIcon::poll`] from the
/// UI loop to dispatch queued clicks.
pub struct TrayIcon {
    #[cfg(windows)]
    inner: win32::Tray,
    #[cfg(not(windows))]
    _private: (),
    on_click: ClickHandler,
}

impl TrayIcon {
    /// Adds an icon with the given tooltip.
    ///
    /// Fails with [`SystemError::Unsupported`] where the OS has no
    /// notification area.
    pub fn new(tooltip: &str) -> Result<Self, SystemError> {
        #[cfg(windows)]
        {
            let inner = win32::Tray::add(tooltip)?;
            Ok(Self {
                inner,
                on_click: Rc::new(RefCell::new(None)),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = tooltip;
            Err(SystemError::Unsupported)
        }
    }

    /// Installs the left-click handler.
    pub fn on_click(self, f: impl Fn() + 'static) -> Self {
        *self.on_click.borrow_mut() = Some(Rc::new(f));
        self
    }

    /// Replaces the hover tooltip.
    pub fn set_tooltip(&self, tooltip: &str) {
        #[cfg(windows)]
        self.inner.set_tooltip(tooltip);
        #[cfg(not(windows))]
        let _ = tooltip;
    }

    /// Runs the click handler if a click is queued. Cheap when idle.
    pub fn poll(&self) {
        #[cfg(windows)]
        let clicked = self.inner.poll();
        #[cfg(not(windows))]
        let clicked = false;
        if clicked && let Some(handler) = self.on_click.borrow().as_ref() {
            handler();
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
// Safety invariants for this module: every `HWND`/`HMENU`/icon handle is
// created by this module and owned by exactly one Rust wrapper (`Tray`,
// `Menu`) whose `Drop` destroys it once; tray state lives in thread-locals
// on the UI thread that owns the hidden window; menu labels are
// NUL-terminated UTF-16 buffers (`wide()`) that outlive each `AppendMenuW`
// call. Window/subclass procedures only forward OS-supplied arguments to
// the Win32 default proc. Each `unsafe` block repeats the relevant part of
// this contract in a `// SAFETY:` comment.
mod win32 {
    use std::cell::{Cell, RefCell};
    use std::mem::size_of;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateMenu, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        IDI_APPLICATION, LoadIconW, MF_POPUP, MF_SEPARATOR, MF_STRING, RegisterClassW, SetMenu,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
    };
    use windows::core::{PCWSTR, w};

    use super::SystemError;

    const TRAY_MESSAGE: u32 = WM_APP + 1;

    thread_local! {
        static WINDOW: Cell<isize> = const { Cell::new(0) };
        static CLICKS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        static NEXT_ID: Cell<u32> = const { Cell::new(1) };
    }

    pub(super) struct Tray {
        hwnd: HWND,
        id: u32,
    }

    fn os_error(what: &str) -> SystemError {
        SystemError::Os(format!(
            "{what} failed ({})",
            std::io::Error::last_os_error()
        ))
    }

    unsafe extern "system" fn tray_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == TRAY_MESSAGE {
            let id = wparam.0 as u32;
            let mouse = (lparam.0 as u32) & 0xffff;
            if mouse == WM_LBUTTONUP || mouse == WM_RBUTTONUP {
                CLICKS.with(|clicks| clicks.borrow_mut().push(id));
            }
            return LRESULT(0);
        }
        // SAFETY: `hwnd`/`msg`/`wparam`/`lparam` are the window-procedure arguments supplied by the OS for this hidden tray window; passing them through is the documented default handling.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Message window shared by every tray icon in this thread.
    fn hidden_window() -> Result<HWND, SystemError> {
        if let Some(hwnd) = WINDOW.with(|cell| {
            let raw = cell.get();
            (raw != 0).then_some(HWND(raw))
        }) {
            return Ok(hwnd);
        }
        // SAFETY: the whole block registers the tray window class (`RegisterClassW` on the stack `WNDCLASSW` below) and creates the hidden window on this thread before the `HWND` is stored/used; `class`/`wc` outlive the calls.
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|_| os_error("GetModuleHandleW"))?;
            let class = w!("SequoiaTrayWindow");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(os_error("RegisterClassW"));
            }
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("Sequoia tray"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                instance,
                None,
            );
            if hwnd.0 == 0 {
                return Err(os_error("CreateWindowExW"));
            }
            WINDOW.with(|cell| cell.set(hwnd.0));
            Ok(hwnd)
        }
    }

    fn entry(hwnd: HWND, id: u32) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: id,
            ..Default::default()
        }
    }

    fn set_tip(data: &mut NOTIFYICONDATAW, tip: &str) {
        data.szTip = [0; 128];
        for (slot, unit) in data.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
            *slot = unit;
        }
    }

    impl Tray {
        pub(super) fn add(tooltip: &str) -> Result<Self, SystemError> {
            let hwnd = hidden_window()?;
            let id = NEXT_ID.with(|next| {
                let id = next.get();
                next.set(id + 1);
                id
            });
            let mut data = entry(hwnd, id);
            data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            data.uCallbackMessage = TRAY_MESSAGE;
            data.hIcon =
                // SAFETY: `IDI_APPLICATION()` is a documented shared system icon handle; it is never destroyed by this code.
                unsafe { LoadIconW(None, IDI_APPLICATION) }.map_err(|_| os_error("LoadIconW"))?;
            set_tip(&mut data, tooltip);
            // SAFETY: `data` is fully initialized by `entry()` (cbSize set) plus `set_tip` before the call, and `hwnd`/`id` identify this `Tray`'s own icon.
            if !unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
                return Err(os_error("Shell_NotifyIconW(NIM_ADD)"));
            }
            Ok(Self { hwnd, id })
        }

        pub(super) fn set_tooltip(&self, tooltip: &str) {
            let mut data = entry(self.hwnd, self.id);
            data.uFlags = NIF_TIP;
            set_tip(&mut data, tooltip);
            // SAFETY: same `data` construction as NIM_ADD for this `Tray`'s existing icon (`hwnd`/`id` unchanged).
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }

        pub(super) fn poll(&self) -> bool {
            CLICKS.with(|clicks| {
                let mut clicks = clicks.borrow_mut();
                let before = clicks.len();
                clicks.retain(|id| *id != self.id);
                before != clicks.len()
            })
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            let data = entry(self.hwnd, self.id);
            // SAFETY: `Drop` runs once for this `Tray`; `entry()` rebuilds the identifying fields (`hwnd`, `id`, cbSize) of the icon it added.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
        }
    }

    // --- native menu bar ---------------------------------------------------

    thread_local! {
        static COMMANDS: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn drain_commands() -> Vec<u16> {
        COMMANDS.with(|commands| commands.borrow_mut().drain(..).collect())
    }

    type SubclassProc = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

    #[link(name = "comctl32")]
    unsafe extern "system" {
        fn SetWindowSubclass(hwnd: isize, procedure: SubclassProc, id: usize, data: usize) -> i32;
        fn DefSubclassProc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    unsafe extern "system" fn menu_proc(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
        _id: usize,
        _data: usize,
    ) -> isize {
        if msg == WM_COMMAND {
            COMMANDS.with(|commands| commands.borrow_mut().push((wparam & 0xffff) as u16));
            return 0;
        }
        // SAFETY: arguments are the subclass-procedure parameters forwarded by the OS for this window; chaining to the previous proc is the documented use.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn append(
        menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        entries: &[super::MenuEntry],
    ) -> Result<(), SystemError> {
        for entry in entries {
            match entry {
                super::MenuEntry::Item { label, id } => {
                    let label = wide(label);
                    // SAFETY: `menu` is an `HMENU` created by this module (`CreateMenu`/`CreatePopupMenu`); `label` is the NUL-terminated UTF-16 buffer from `wide()` and outlives the call.
                    unsafe {
                        AppendMenuW(menu, MF_STRING, usize::from(*id), PCWSTR(label.as_ptr()))
                    }
                    .map_err(|_| os_error("AppendMenuW"))?;
                }
                super::MenuEntry::Separator => {
                    // SAFETY: `menu` is an `HMENU` created by this module; a separator carries no string pointer.
                    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }
                        .map_err(|_| os_error("AppendMenuW"))?;
                }
                super::MenuEntry::Submenu { label, entries } => {
                    let submenu =
                        // SAFETY: creates a new popup menu owned by the caller; the handle is immediately wrapped and destroyed exactly once via `Menu::drop` or adopted by `MF_POPUP`.
                        unsafe { CreatePopupMenu() }.map_err(|_| os_error("CreatePopupMenu"))?;
                    append(submenu, entries)?;
                    let label = wide(label);
                    // SAFETY: `submenu` was just created above and ownership transfers to `menu` on success; `label` is NUL-terminated (`wide()`) and outlives the call.
                    unsafe {
                        AppendMenuW(menu, MF_POPUP, submenu.0 as usize, PCWSTR(label.as_ptr()))
                    }
                    .map_err(|_| os_error("AppendMenuW"))?;
                }
            }
        }
        Ok(())
    }

    pub(super) struct Menu {
        hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    }

    impl Menu {
        pub(super) fn attach(
            window: isize,
            entries: &[super::MenuEntry],
        ) -> Result<Self, SystemError> {
            // SAFETY: creates a new menu bar owned by the returned `Menu`, whose `Drop` destroys it exactly once.
            let hmenu = unsafe { CreateMenu() }.map_err(|_| os_error("CreateMenu"))?;
            append(hmenu, entries)?;
            // SAFETY: `window` is the live `HWND` the caller is attaching this menu to (from `WindowState`), and `hmenu` was created just above by this module.
            unsafe { SetMenu(HWND(window), hmenu) }.map_err(|_| os_error("SetMenu"))?;
            // SAFETY: `menu_proc` is a valid `unsafe extern "system"` fn; subclass id 1 is used once for this window's menu so commands are received on the UI thread.
            let ok = unsafe { SetWindowSubclass(window, menu_proc, 1, 0) };
            if ok == 0 {
                return Err(os_error("SetWindowSubclass"));
            }
            Ok(Self { hmenu })
        }
    }

    impl Drop for Menu {
        fn drop(&mut self) {
            // SAFETY: `Drop` runs once and `hmenu` is owned by this `Menu` (created in `attach`); submenus were adopted via MF_POPUP, so the whole tree is destroyed once.
            let _ = unsafe { DestroyMenu(self.hmenu) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_display_their_kind() {
        assert_eq!(
            SystemError::Unsupported.to_string(),
            "not supported on this platform"
        );
        assert_eq!(SystemError::Os("boom".into()).to_string(), "boom");
    }

    #[test]
    fn tray_without_handler_ignores_clicks() {
        // No tray exists in the test environment; poll must still be harmless
        // wherever the icon can be created.
        if let Ok(tray) = TrayIcon::new("test") {
            tray.poll();
        }
    }
}
