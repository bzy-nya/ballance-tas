use bevy::{ecs::system::NonSendMarker, log::warn, prelude::*};

#[cfg(target_os = "macos")]
pub(super) fn install(app: &mut App, png: &'static [u8]) {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    app.add_systems(Startup, move |_: NonSendMarker| {
        let Some(main_thread) = MainThreadMarker::new() else {
            warn!("The Dock icon must be installed on the main thread");
            return;
        };
        let data = NSData::with_bytes(png);
        let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) else {
            warn!("Could not decode the Dock icon");
            return;
        };
        // AppKit requires a non-nil NSImage when setting the application icon.
        unsafe {
            NSApplication::sharedApplication(main_thread).setApplicationIconImage(Some(&icon))
        };
    });
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(super) fn install(app: &mut App, png: &'static [u8]) {
    use bevy::{window::PrimaryWindow, winit::WINIT_WINDOWS};
    #[cfg(target_os = "windows")]
    use winit::platform::windows::WindowExtWindows;
    use winit::window::Icon;

    app.add_systems(
        Startup,
        move |_: NonSendMarker, primary: Query<Entity, With<PrimaryWindow>>| {
            let Ok(entity) = primary.single() else {
                return;
            };
            let Ok(image) = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            else {
                warn!("Could not decode the window icon");
                return;
            };
            let rgba = image.into_rgba8();
            let (width, height) = rgba.dimensions();
            let Ok(icon) = Icon::from_rgba(rgba.into_raw(), width, height) else {
                warn!("Could not create the window icon");
                return;
            };
            WINIT_WINDOWS.with_borrow(|windows| {
                if let Some(window) = windows.get_window(entity) {
                    #[cfg(target_os = "windows")]
                    window.set_taskbar_icon(Some(icon.clone()));
                    window.set_window_icon(Some(icon));
                }
            });
        },
    );
}
