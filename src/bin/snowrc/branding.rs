use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::{Arc, LazyLock};
use windows_sys::Win32::{
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::{
        GCLP_HICON, HICON, ICON_BIG, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW, LoadImageW,
        SendMessageW, WM_SETICON,
    },
};

const PNG: &[u8] = include_bytes!("../../../installer/assets/logo.png");
// Resource ID from installer/snowrc.rc (MAKEINTRESOURCEW).
const ICON_RESOURCE: *const u16 = std::ptr::without_provenance(1);

pub(crate) fn window_icon() -> Arc<egui::IconData> {
    static ICON: LazyLock<Arc<egui::IconData>> = LazyLock::new(|| {
        let image = image::load_from_memory_with_format(PNG, image::ImageFormat::Png)
            .expect("embedded SnowRC logo")
            .into_rgba8();
        Arc::new(egui::IconData {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        })
    });
    Arc::clone(&ICON)
}

pub(crate) fn paint(ui: &egui::Ui, rect: egui::Rect) {
    let key = egui::Id::new("snowrc-brand-texture");
    let cached = ui
        .ctx()
        .data(|data| data.get_temp::<egui::TextureHandle>(key));
    let texture = cached.unwrap_or_else(|| {
        let icon = window_icon();
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.rgba,
        );
        let texture = ui
            .ctx()
            .load_texture("SnowRC logo", image, egui::TextureOptions::LINEAR);
        ui.ctx()
            .data_mut(|data| data.insert_temp(key, texture.clone()));
        texture
    });
    ui.painter().image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

pub(crate) fn set_taskbar_icon(context: &eframe::CreationContext<'_>) {
    let Ok(handle) = context.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as _;
    unsafe {
        // LoadIconW returns a shared module resource that outlives every viewport.
        let icon = LoadIconW(GetModuleHandleW(std::ptr::null()), ICON_RESOURCE);
        if !icon.is_null() {
            #[cfg(target_pointer_width = "64")]
            windows_sys::Win32::UI::WindowsAndMessaging::SetClassLongPtrW(
                hwnd,
                GCLP_HICON,
                icon as isize,
            );
            #[cfg(target_pointer_width = "32")]
            windows_sys::Win32::UI::WindowsAndMessaging::SetClassLongW(
                hwnd,
                GCLP_HICON,
                icon as i32,
            );
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as isize);
        }
    }
}

pub(super) fn tray_icon() -> HICON {
    // The tray owns and destroys this non-shared, size-specific handle.
    unsafe {
        LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            ICON_RESOURCE,
            IMAGE_ICON,
            48,
            48,
            LR_DEFAULTCOLOR,
        )
    }
}
