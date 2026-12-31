use eframe::egui;
use smd_core::services::emulator::{CONTROLLER_TYPES, EmuSettings};

fn text(ui: &mut egui::Ui, name: &str, value: &mut Option<String>, hint: &str) {
    ui.horizontal(|ui| {
        ui.add_sized([144., 34.], egui::Label::new(name));
        let mut field = value.clone().unwrap_or_default();
        if ui
            .add_sized(
                [ui.available_width(), 34.],
                egui::TextEdit::singleline(&mut field)
                    .hint_text(hint)
                    .vertical_align(egui::Align::Center)
                    .background_color(crate::PANEL)
                    .margin(egui::Margin::symmetric(10, 6)),
            )
            .changed()
        {
            *value = (!field.trim().is_empty()).then_some(field);
        }
    });
}

fn toggle(ui: &mut egui::Ui, label: &str, value: &mut Option<bool>) {
    let mut enabled = value.unwrap_or(false);
    if ui.checkbox(&mut enabled, label).changed() {
        *value = Some(enabled);
    }
}

fn number<T: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    name: &str,
    value: &mut Option<T>,
    default: T,
    max: T,
) {
    ui.horizontal(|ui| {
        ui.label(name);
        let mut number = value.unwrap_or(default);
        if ui
            .add(egui::DragValue::new(&mut number).range(T::from_f64(0.)..=max))
            .changed()
        {
            *value = Some(number);
        }
        if value.is_some() && ui.small_button(tr!("Reset", "Сбросить")).clicked() {
            *value = None;
        }
    });
}

pub fn controller(ui: &mut egui::Ui, config: &mut EmuSettings) {
    egui::ComboBox::from_label(tr!("Controller type", "Тип контроллера"))
        .selected_text(
            config
                .controller_type
                .as_deref()
                .unwrap_or(tr!("Auto", "Авто")),
        )
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut config.controller_type, None, tr!("Auto", "Авто"));
            for kind in CONTROLLER_TYPES {
                ui.selectable_value(&mut config.controller_type, Some(kind.to_owned()), kind);
            }
        });
}

pub fn network(ui: &mut egui::Ui, config: &mut EmuSettings) {
    toggle(
        ui,
        tr!("Disable networking", "Отключить сеть"),
        &mut config.disable_networking,
    );
    toggle(
        ui,
        tr!(
            "Allow connections outside the LAN",
            "Разрешить подключения вне LAN"
        ),
        &mut config.disable_lan_only,
    );
    number(
        ui,
        tr!("Port", "Порт"),
        &mut config.listen_port,
        47584,
        65535,
    );
    toggle(
        ui,
        tr!("Disable lobby creation", "Отключить создание лобби"),
        &mut config.disable_lobby_creation,
    );
    toggle(
        ui,
        tr!("Share leaderboards", "Обмен таблицами лидеров"),
        &mut config.share_leaderboards_over_network,
    );
}

pub fn search(ui: &mut egui::Ui, query: &mut String) {
    crate::theme::search_field(
        ui,
        query,
        tr!("Search settings", "Поиск по настройкам"),
        ui.available_width(),
        38.,
    );
}

pub fn edit(ui: &mut egui::Ui, config: &mut EmuSettings, query: &str) {
    let query = query.trim().to_lowercase();
    let matches = |label: &str| label.to_lowercase().contains(&query);
    let mut found = false;
    macro_rules! fields {
        ($title:expr, $($label:expr => $kind:ident($key:ident $(,$arg:expr)*)),+ $(,)?) => {
            if matches($title) $(|| matches($label))+ {
                if found {
                    ui.separator();
                }
                found = true;
                ui.label(egui::RichText::new($title).size(18.).strong());
                $(if matches($title) || matches($label) {
                    $kind(ui, $label, &mut config.$key $(,$arg)*);
                })+
            }
        }
    }
    fields!(tr!("Profile", "Профиль"),
        tr!("Player name", "Имя игрока") => text(account_name, tr!("Name", "Имя")),
        "SteamID" => text(account_steamid, "SteamID64"),
        tr!("Language", "Язык") => text(language, crate::language::steam()),
        tr!("Country code", "Код страны") => text(ip_country, tr!("US", "RU")),
        tr!("Show avatar", "Отображать аватар") => toggle(enable_account_avatar)
    );
    fields!(tr!("Saves", "Сохранения"),
        tr!("Local path", "Локальный путь") => text(local_save_path, tr!("Folder path", "Путь к папке")),
        tr!("Folder name", "Название папки") => text(saves_folder_name, "GSE Saves")
    );
    fields!(tr!("System", "Система"),
        tr!("Offline mode", "Офлайн-режим") => toggle(offline),
        "Steam Deck" => toggle(steam_deck),
        tr!("Proton mode", "Режим Proton") => toggle(is_under_proton)
    );
    fields!(tr!("Statistics", "Статистика"),
        tr!("Record playtime", "Записывать время игры") => toggle(record_playtime),
        tr!("Pause total playtime when unfocused", "При потере фокуса приостанавливать общее время") => toggle(pause_total_when_unfocused),
        tr!("Pause session time when unfocused", "При потере фокуса приостанавливать время сеанса") => toggle(pause_session_when_unfocused),
        tr!("Allow unknown stats", "Разрешить неизвестную статистику") => toggle(allow_unknown_stats)
    );
    fields!(tr!("Overlay", "Оверлей"),
        tr!("Experimental overlay", "Экспериментальный оверлей") => toggle(enable_experimental_overlay),
        tr!("Startup delay (s)", "Задержка запуска, с") => number(hook_delay_sec,0,600),
        tr!("Overlay shortcut", "Клавиши оверлея") => text(key_combo,"shift + tab"),
        tr!("Screenshot shortcut", "Клавиши скриншота") => text(screenshot_combo,"f12"),
        tr!("Screenshots", "Скриншоты") => toggle(enable_screenshot),
        tr!("Always show FPS", "Всегда показывать FPS") => toggle(overlay_always_show_fps),
        tr!("Frame time", "Время кадра") => toggle(overlay_always_show_frametime),
        tr!("Playtime", "Время игры") => toggle(overlay_always_show_playtime),
        tr!("Player details", "Данные игрока") => toggle(overlay_always_show_user_info),
        tr!("Hide achievement notifications", "Скрывать уведомления о достижениях") => toggle(disable_achievement_notification),
        tr!("Hide achievement progress", "Скрывать прогресс достижений") => toggle(disable_achievement_progress),
        tr!("Hide friend notifications", "Скрывать уведомления друзей") => toggle(disable_friend_notification),
        tr!("Hide warnings", "Скрывать предупреждения") => toggle(disable_warning_any),
        tr!("Font size", "Размер шрифта") => number(font_size,16.,128.),
        tr!("Notification duration (s)", "Длительность уведомлений, с") => number(notification_duration_achievement,7.,120.),
        tr!("Font", "Шрифт") => text(font_override,tr!("Font path", "Путь к шрифту"))
    );
    if !found {
        ui.label(tr!("No settings found", "Настройки не найдены"));
    }
}
