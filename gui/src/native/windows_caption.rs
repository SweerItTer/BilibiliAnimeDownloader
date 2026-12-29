use std::{cell::Cell, io};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::VK_SPACE,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            DefWindowProcW, GetClientRect, GetWindowLongW, IsZoomed, PostMessageW,
            TranslateMessage, GWL_STYLE, HTCAPTION, HTCLIENT, HTCLOSE, HTMAXBUTTON, HTMINBUTTON,
            MSG, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, USER_DEFAULT_SCREEN_DPI,
            WM_CANCELMODE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCDESTROY, WM_NCHITTEST,
            WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
            WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_SYSCOMMAND, WM_SYSKEYDOWN, WS_SYSMENU,
        },
    },
};

struct Caption {
    height: f32,
    button_width: f32,
    pressed: Cell<u32>,
}

pub(super) fn install(window: &gpui::Window, height: f32, button_width: f32) -> io::Result<()> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(io::Error::other("expected a Win32 window handle"));
    };
    let data = Box::into_raw(Box::new(Caption {
        height,
        button_width,
        pressed: Cell::new(0),
    }));
    // SAFETY: the live GPUI window belongs to this thread. The subclass owns data
    // from successful registration to WM_NCDESTROY; on failure we reclaim it here.
    if unsafe {
        SetWindowSubclass(
            handle.hwnd.get() as HWND,
            Some(caption_proc),
            0,
            data as usize,
        )
    } == 0
    {
        unsafe { drop(Box::from_raw(data)) };
        return Err(io::Error::other("SetWindowSubclass failed"));
    }
    Ok(())
}

unsafe extern "system" fn caption_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let data = data as *mut Caption;
    if msg == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(hwnd, Some(caption_proc), id);
            drop(Box::from_raw(data));
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
    }
    // SAFETY: registration retains this state until WM_NCDESTROY on the same thread.
    let caption = unsafe { &*data };
    let hit = wparam as u32;
    let button = matches!(hit, HTCLOSE | HTMAXBUTTON | HTMINBUTTON);
    match msg {
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
            caption.pressed.set(if button { hit } else { 0 });
            if button {
                return 0;
            }
        }
        WM_NCLBUTTONUP => {
            let pressed = caption.pressed.replace(0);
            if button {
                if pressed == hit {
                    let command = match hit {
                        HTCLOSE => SC_CLOSE,
                        HTMINBUTTON => SC_MINIMIZE,
                        _ if unsafe { IsZoomed(hwnd) } != 0 => SC_RESTORE,
                        _ => SC_MAXIMIZE,
                    };
                    // Native commands keep WM_CLOSE on GPUI's existing shutdown path.
                    unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0) };
                }
                return 0;
            }
        }
        WM_CANCELMODE | WM_NCMOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP => caption.pressed.set(0),
        _ => {}
    }
    if wparam == HTCAPTION as WPARAM
        && matches!(
            msg,
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP
        )
    {
        // Let Windows run the native move/menu loops without a GPUI input callback in progress.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    // GPUI dispatches system keys without TranslateMessage. Translate Alt+Space into
    // WM_SYSCHAR so the standard Windows procedure can open the system menu.
    if msg == WM_SYSKEYDOWN && wparam == WPARAM::from(VK_SPACE) && lparam & (1 << 29) != 0 {
        unsafe {
            TranslateMessage(&MSG {
                hwnd,
                message: msg,
                wParam: wparam,
                lParam: lparam,
                ..MSG::default()
            });
        }
    }

    if msg == WM_NCHITTEST {
        let (height, button_width) = (caption.height, caption.button_width);
        let hit = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        return if hit == HTCLIENT as LRESULT {
            caption_hit(hwnd, lparam, height, button_width)
        } else {
            hit
        };
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn caption_hit(hwnd: HWND, lparam: LPARAM, height: f32, button_width: f32) -> LRESULT {
    // GPUI removes WS_SYSMENU when it enters fullscreen and restores it on exit.
    if (unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32) & WS_SYSMENU == 0 {
        return HTCLIENT as LRESULT;
    }

    let mut point = POINT {
        x: i32::from(lparam as i16),
        y: i32::from((lparam >> 16) as i16),
    };
    let mut rect = RECT::default();
    if unsafe { ScreenToClient(hwnd, &mut point) == 0 || GetClientRect(hwnd, &mut rect) == 0 } {
        return HTCLIENT as LRESULT;
    }

    let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / USER_DEFAULT_SCREEN_DPI as f32;
    let height = height * scale;
    let width = button_width * scale;
    if point.x < rect.left
        || point.x >= rect.right
        || point.y < rect.top
        || point.y >= rect.bottom
        || (point.y - rect.top) as f32 >= height
    {
        return HTCLIENT as LRESULT;
    }

    let from_right = (rect.right - point.x) as f32;
    (if from_right <= width {
        HTCLOSE
    } else if from_right <= 2. * width {
        HTMAXBUTTON
    } else if from_right <= 3. * width {
        HTMINBUTTON
    } else {
        HTCAPTION
    }) as LRESULT
}
