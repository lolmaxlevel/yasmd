use crate::Result;
use crate::language::{self, Language};
use crate::theme;
use eframe::egui::{self, RichText};
use serde::{Deserialize, Serialize};
use smd_core::services::emulator::{EmuSettings, Variant};
use std::{env, io, ptr};
use std::{fs, path::Path};
use windows_sys::Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*};

fn target(key: &str) -> Vec<u16> {
    format!("YASMD/{key}").encode_utf16().chain([0]).collect()
}

pub fn read(key: &str) -> Result<String> {
    let name = target(key);
    let mut credential = ptr::null_mut();
    // CredReadW owns the returned buffer until CredFree.
    unsafe {
        if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(env::var(key).unwrap_or_default());
            }
            return Err(error.into());
        }
        let blob = &*credential;
        let bytes = if blob.CredentialBlobSize == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(blob.CredentialBlob, blob.CredentialBlobSize as usize)
                .to_vec()
        };
        CredFree(credential.cast());
        Ok(String::from_utf8(bytes)?)
    }
}

pub fn save(key: &str, value: &str) -> Result<()> {
    let mut name = target(key);
    let mut bytes = value.trim().as_bytes().to_vec();
    if bytes.len() > 2560 || value.contains(['\r', '\n', '\0']) {
        return Err(tr!("Invalid value", "Некорректное значение").into());
    }
    // Both buffers remain live for the synchronous Windows API call.
    unsafe {
        let mut credential: CREDENTIALW = std::mem::zeroed();
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = name.as_mut_ptr();
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        credential.CredentialBlobSize = bytes.len() as u32;
        credential.CredentialBlob = bytes.as_mut_ptr();
        if CredWriteW(&credential, 0) == 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

const PROFILE: &str = "engine/emulator-defaults.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Defaults {
    pub config: EmuSettings,
    pub variant: Variant,
    pub auto_data: bool,
    pub auto_controller: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            config: EmuSettings::default(),
            variant: Variant::Regular,
            auto_data: true,
            auto_controller: true,
        }
    }
}

impl Defaults {
    pub fn load() -> Result<Self> {
        Self::read_from(Path::new(PROFILE))
    }

    fn read_from(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write_to(&self, path: &Path) -> Result<()> {
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.persist(path)?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Tab {
    #[default]
    Downloads,
    Emulator,
    Network,
    Installation,
}

#[derive(Default)]
pub struct Settings {
    language: Language,
    transfer: crate::download::Options,
    servers: crate::download::Servers,
    pub hubcap: String,
    pub ryuu: String,
    pub use_account: bool,
    defaults: Defaults,
    tab: Tab,
    query: String,
    feedback: Option<(String, egui::Color32)>,
}
impl Settings {
    pub fn load() -> Result<Self> {
        Ok(Self {
            language: language::current(),
            hubcap: read("YASMD_HUBCAP")?,
            ryuu: read("YASMD_RYUU")?,
            use_account: read("YASMD_USE_ACCOUNT")? == "1",
            transfer: crate::download::Options::load()?,
            defaults: Defaults::load()?,
            ..Default::default()
        })
    }
    fn store(&self) -> Result<()> {
        if self.defaults.config.listen_port == Some(0) {
            return Err(tr!(
                "Enter a port between 1 and 65535 under Network and controller",
                "Укажите порт от 1 до 65535 в разделе «Сеть и контроллер»"
            )
            .into());
        }
        for (key, value) in [
            ("YASMD_HUBCAP", &self.hubcap),
            ("YASMD_RYUU", &self.ryuu),
            ("YASMD_USE_ACCOUNT", &u8::from(self.use_account).to_string()),
        ] {
            if read(key)? != *value {
                save(key, value)?
            }
        }
        if self.transfer != crate::download::Options::load()? {
            for (key, value) in self.transfer.values() {
                if read(key)? != value {
                    save(key, &value)?;
                }
            }
        }
        if self.defaults != Defaults::load()? {
            self.defaults.write_to(Path::new(PROFILE))?;
        }
        language::save(self.language)
    }
}

impl Settings {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        use crate::patches::options;
        let before = self.defaults.clone();
        let transfer = self.transfer.clone();
        let downloads = (self.hubcap.clone(), self.ryuu.clone(), self.use_account);
        let language = self.language;
        ui.set_max_width(740.);
        ui.horizontal(|ui| {
            theme::heading(ui, tr!("Settings", "Настройки"));
            ui.add_space(12.);
            ui.label(tr!("Interface language", "Язык интерфейса"));
            ui.selectable_value(&mut self.language, Language::English, "English");
            ui.selectable_value(&mut self.language, Language::Russian, "Русский");
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 18.;
            for (tab, label) in [
                (Tab::Downloads, tr!("Downloads", "Загрузки")),
                (Tab::Emulator, tr!("Emulator", "Эмулятор")),
                (
                    Tab::Network,
                    tr!("Network and controller", "Сеть и контроллер"),
                ),
                (
                    Tab::Installation,
                    tr!("Patch installation", "Установка патча"),
                ),
            ] {
                if theme::tab(ui, label, self.tab == tab) {
                    self.tab = tab;
                }
            }
        });
        ui.separator();
        if self.tab != Tab::Downloads {
            ui.label(RichText::new(tr!("Applies to new installations. Use Patches to edit settings for a specific game.", "Для новых установок. Настройки отдельной игры можно изменить в разделе «Патчи».")).color(theme::MUTED));
        }
        if self.tab == Tab::Emulator {
            options::search(ui, &mut self.query);
        }
        let height = (ui.available_height() - 98.).max(60.);
        egui::ScrollArea::vertical()
            .id_salt(("preferences", self.tab as u8, &self.query))
            .max_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                match self.tab {
                    Tab::Downloads => self.downloads(ui),
                    Tab::Emulator => {
                        ui.spacing_mut().item_spacing.y = 12.;
                        options::edit(ui, &mut self.defaults.config, &self.query);
                    }
                    Tab::Network => {
                        ui.label(
                            RichText::new(tr!("Controller", "Контроллер"))
                                .size(19.)
                                .strong(),
                        );
                        options::controller(ui, &mut self.defaults.config);
                        ui.separator();
                        ui.label(RichText::new(tr!("Network", "Сеть")).size(19.).strong());
                        options::network(ui, &mut self.defaults.config);
                    }
                    Tab::Installation => {
                        ui.label(
                            RichText::new(tr!("gbe_fork variant", "Вариант gbe_fork"))
                                .size(19.)
                                .strong(),
                        );
                        ui.horizontal(|ui| {
                            ui.selectable_value(
                                &mut self.defaults.variant,
                                Variant::Regular,
                                "Regular",
                            );
                            ui.selectable_value(
                                &mut self.defaults.variant,
                                Variant::Experimental,
                                "Experimental",
                            );
                        });
                        ui.separator();
                        ui.label(
                            RichText::new(tr!("After installation", "После установки"))
                                .size(19.)
                                .strong(),
                        );
                        ui.checkbox(
                            &mut self.defaults.auto_data,
                            tr!("Update game data", "Обновить данные игры"),
                        );
                        ui.checkbox(
                            &mut self.defaults.auto_controller,
                            tr!("Download Steam Input", "Загрузить Steam Input"),
                        );
                    }
                }
            });
        if before != self.defaults
            || language != self.language
            || transfer != self.transfer
            || downloads != (self.hubcap.clone(), self.ryuu.clone(), self.use_account)
        {
            self.feedback = Some((
                tr!("Unsaved changes", "Есть несохранённые изменения").into(),
                theme::MUTED,
            ));
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let save = ui
                .add_sized([144., 40.], theme::primary(tr!("Save", "Сохранить")))
                .on_hover_text(tr!(
                    "Save all sections (Ctrl+S)",
                    "Сохранить все разделы (Ctrl+S)"
                ))
                .clicked()
                || ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::S));
            if save {
                self.feedback = Some(match self.store() {
                    Ok(()) => (
                        tr!("Settings saved", "Настройки сохранены").into(),
                        theme::GREEN,
                    ),
                    Err(error) => (error.to_string(), egui::Color32::LIGHT_RED),
                });
            }
            if ui
                .button(tr!("Discard changes", "Отменить изменения"))
                .clicked()
            {
                match Self::load() {
                    Ok(mut saved) => {
                        saved.tab = self.tab;
                        *self = saved;
                    }
                    Err(error) => {
                        self.feedback = Some((error.to_string(), egui::Color32::LIGHT_RED))
                    }
                }
            }
            if self.tab != Tab::Downloads
                && ui
                    .button(tr!("Reset profile", "Сбросить профиль"))
                    .on_hover_text(tr!(
                        "Restore default emulator, network and installation settings",
                        "Вернуть исходные параметры эмулятора, сети и установки"
                    ))
                    .clicked()
            {
                self.defaults = Defaults::default();
                self.feedback = Some((
                    tr!(
                        "Save changes for new installations",
                        "Сохраните изменения для новых установок"
                    )
                    .into(),
                    theme::MUTED,
                ));
            }
        });
        if let Some((text, color)) = &self.feedback {
            ui.label(RichText::new(text).color(*color));
        }
    }

    fn downloads(&mut self, ui: &mut egui::Ui) {
        let section = egui::Frame::new()
            .fill(crate::PANEL)
            .corner_radius(9)
            .inner_margin(18);
        section.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.servers.show(ui, &mut self.transfer);
        });
        section.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(tr!("Manifest sources", "Источники манифестов"))
                    .size(19.)
                    .strong(),
            );
            for (label, key) in [("Hubcap", &mut self.hubcap), ("Ryuu", &mut self.ryuu)] {
                ui.horizontal(|ui| {
                    ui.add_sized([85., 40.], egui::Label::new(label));
                    ui.add_sized(
                        [ui.available_width(), 40.],
                        egui::TextEdit::singleline(key)
                            .password(true)
                            .hint_text(tr!("API key", "Ключ API"))
                            .background_color(theme::RAIL)
                            .vertical_align(egui::Align::Center)
                            .margin(egui::Margin::symmetric(12, 8)),
                    );
                });
            }
        });
        section.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(tr!("Steam sign-in", "Авторизация Steam"))
                    .size(19.)
                    .strong(),
            );
            ui.checkbox(
                &mut self.use_account,
                tr!(
                    "Request missing keys through Steam",
                    "Запрашивать недостающие ключи через Steam"
                ),
            );
            ui.label(
                RichText::new(tr!(
                    "Confirm sign-in with the QR code in the Steam app during download.",
                    "При загрузке подтвердите вход по QR-коду в приложении Steam."
                ))
                .color(theme::MUTED),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulator_defaults_round_trip_without_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("engine/defaults.json");
        assert_eq!(Defaults::read_from(&path).unwrap(), Defaults::default());
        let mut profile = Defaults::default();
        profile.config.language = Some("russian".into());
        profile.config.offline = Some(false);
        profile.config.listen_port = Some(47585);
        profile.config.controller_type = Some("XBOXONE".into());
        profile.variant = Variant::Experimental;
        profile.auto_controller = false;
        profile.write_to(&path).unwrap();
        assert_eq!(Defaults::read_from(&path).unwrap(), profile);
        profile.write_to(&path).unwrap();
        let data = fs::read_to_string(path).unwrap();
        assert!(!data.contains("hubcap") && !data.contains("ryuu"));
    }

    #[test]
    fn settings_save_is_visible_on_every_tab() {
        let ctx = egui::Context::default();
        crate::setup(&ctx);
        for size in [[440., 420.], [855., 660.]] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size.into());
            for tab in [
                Tab::Downloads,
                Tab::Emulator,
                Tab::Network,
                Tab::Installation,
            ] {
                let mut settings = Settings {
                    tab,
                    ..Default::default()
                };
                for _ in 0..2 {
                    let output = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default()
                                .frame(egui::Frame::new())
                                .show(ctx, |ui| {
                                    egui::Frame::new()
                                        .inner_margin(egui::Margin::symmetric(22, 16))
                                        .show(ui, |ui| settings.show(ui));
                                });
                        },
                    );
                    let save = output
                        .shapes
                        .iter()
                        .find_map(|shape| {
                            if let egui::Shape::Text(text) = &shape.shape
                                && text.galley.text() == "Save"
                            {
                                return Some(text.galley.rect.translate(text.pos.to_vec2()));
                            }
                            None
                        })
                        .unwrap();
                    assert!(screen.contains_rect(save), "{screen:?} {save:?}");
                }
            }
        }
    }
}
