//! Linux StatusNotifierItem. Registration runs off the UI thread.
use std::cell::RefCell;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, LazyLock,
};

use crate::{app, i18n::t};
use ksni::blocking::TrayMethods;

struct Tray {
    online: Arc<AtomicBool>,
}

thread_local! {
    static HANDLE: RefCell<Option<(ksni::blocking::Handle<Tray>, Arc<AtomicBool>)>> = const { RefCell::new(None) };
}

pub fn start(hidden: bool) {
    // The panel may register after XDG autostart. Never leave an unreachable manager.
    if hidden {
        slint::Timer::single_shot(std::time::Duration::from_secs(20), || {
            if !available() {
                app::restore_if_hidden();
            }
        });
    }
    std::thread::spawn(move || {
        for attempt in 0..=15 {
            let online = Arc::new(AtomicBool::new(true));
            let tray = Tray { online: online.clone() };
            match tray.spawn() {
                Ok(handle) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        HANDLE.with(|h| h.replace(Some((handle, online))));
                    });
                }
                Err(_) if hidden && attempt < 15 => {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    continue;
                }
                Err(error) => {
                    eprintln!("VibeLauncher: {error}");
                    if hidden {
                        app::restore_if_hidden();
                    }
                }
            }
            break;
        }
    });
}

pub fn available() -> bool {
    HANDLE.with_borrow(|handle| {
        handle
            .as_ref()
            .is_some_and(|(service, online)| !service.is_closed() && online.load(Ordering::Acquire))
    })
}

pub fn refresh_menu() {
    HANDLE.with_borrow(|handle| {
        if let Some((service, _)) = handle {
            service.update(|_| ());
        }
    });
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "vibelauncher".into()
    }

    fn title(&self) -> String {
        "VibeLauncher".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        static ICON: LazyLock<ksni::Icon> = LazyLock::new(|| {
            let image = image::load_from_memory(include_bytes!("../icons/64x64.png"))
                .expect("bundled tray icon")
                .into_rgba8();
            let (width, height) = image.dimensions();
            let mut data = image.into_raw();
            for pixel in data.chunks_exact_mut(4) {
                pixel.rotate_right(1); // RGBA to network-order ARGB
            }
            ksni::Icon {
                width: width as i32,
                height: height as i32,
                data,
            }
        });
        vec![ICON.clone()]
    }

    fn activate(&mut self, _: i32, _: i32) {
        app::on_second_start(Vec::new());
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: format!("{} VibeLauncher", t("action.open")),
                activate: Box::new(|_| app::on_second_start(Vec::new())),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: format!("{} VibeLauncher", t("action.quit")),
                activate: Box::new(|_| {
                    let _ = slint::quit_event_loop();
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        self.online.store(false, Ordering::Release);
        app::restore_if_hidden();
        true
    }

    fn watcher_online(&self) {
        self.online.store(true, Ordering::Release);
    }
}
