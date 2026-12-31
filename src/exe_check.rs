use eframe::egui::{self, Color32, RichText};
use smd_core::services::steamless::has_steamstub_drm;
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

struct Entry {
    path: PathBuf,
    result: Result<bool, String>,
}

fn inspect(root: &Path) -> Vec<Entry> {
    let mut entries = Vec::new();
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let path = error.path().unwrap_or(root);
                entries.push(Entry {
                    path: path.strip_prefix(root).unwrap_or(path).to_owned(),
                    result: Err(error.to_string()),
                });
                continue;
            }
        };
        let path = entry.path();
        if !entry.file_type().is_file()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            continue;
        }
        entries.push(Entry {
            path: path.strip_prefix(root).unwrap_or(path).to_owned(),
            result: has_steamstub_drm(path),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

#[derive(Default)]
pub struct Scan {
    pending: Option<mpsc::Receiver<Vec<Entry>>>,
    entries: Option<Vec<Entry>>,
}

impl Scan {
    pub fn start(&mut self, ctx: &egui::Context, root: PathBuf) {
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        self.entries = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(inspect(&root));
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self) -> bool {
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(entries) => {
                    self.entries = Some(entries);
                    self.pending = None;
                    return true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        false
    }

    pub fn steamstub(&self) -> impl Iterator<Item = &Path> {
        self.entries
            .iter()
            .flatten()
            .filter(|entry| matches!(entry.result, Ok(true)))
            .map(|entry| entry.path.as_path())
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<PathBuf> {
        if self.pending.is_some() {
            ui.spinner();
            ui.label(tr!("Checking files…", "Проверка файлов…"));
        } else if self.entries.is_none() {
            ui.label(tr!("Check interrupted", "Проверка прервана"));
        }
        let entries = self.entries.as_ref()?;
        if entries.is_empty() {
            ui.label(tr!(
                "No EXE files in the game folder",
                "В папке игры нет EXE"
            ));
            return None;
        }
        let checked = entries.iter().filter(|entry| entry.result.is_ok()).count();
        let found = self.steamstub().count();
        ui.strong(tr_format!(
            "Checked · {checked}    SteamStub indicators · {found}",
            "Проверено · {checked}    Признаки SteamStub · {found}"
        ));
        ui.label(tr!(
            "This check detects SteamStub indicators only.",
            "Проверка ищет признаки SteamStub. Другие виды защиты она не определяет."
        ));
        for entry in entries {
            ui.separator();
            ui.label(RichText::new(entry.path.display().to_string()).strong());
            match &entry.result {
                Ok(true) => {
                    ui.colored_label(
                        Color32::from_rgb(248, 183, 86),
                        tr!(
                            "SteamStub indicators detected",
                            "Обнаружены признаки SteamStub"
                        ),
                    );
                    if ui
                        .button(tr!("Select for Steamless", "Выбрать для Steamless"))
                        .clicked()
                    {
                        return Some(entry.path.clone());
                    }
                }
                Ok(false) => {
                    ui.label(tr!(
                        "No SteamStub indicators found",
                        "Признаков SteamStub не найдено"
                    ));
                }
                Err(error) => {
                    ui.colored_label(
                        Color32::LIGHT_RED,
                        tr_format!("Check failed · {error}", "Не удалось проверить · {error}"),
                    );
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_invalid_exe_and_skips_non_executables() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("broken.EXE"), b"bad").unwrap();
        std::fs::write(temp.path().join("other.dll"), b"bad").unwrap();
        let entries = inspect(temp.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, Path::new("broken.EXE"));
        assert!(entries[0].result.is_err());
    }
}
