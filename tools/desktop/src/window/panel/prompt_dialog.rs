//! Окно ввода текста в панели (FR116): имя пресета и числа настроек вместо системной клавиатуры телефона.
//!
//! Приложение просит текст через службу ввода платформы ПК; запрос лежит на доске [`PromptBoard`] (её видят и это
//! окно, и агент). Enter — готово (`Entered`), Esc или кнопка «Отмена» — `Cancelled`. Ответ снимает запрос с доски
//! (`take_open_prompt`) со сверкой номера: пока человек печатал, приложение могло вытеснить запрос новым, и тогда
//! ответ на старый номер был бы устаревшим.

use desktop_platform::text_input::{TextAnswer, TextPrompt};
use shell_contract::text_input::TextPurpose;

use super::PanelBackend;

/// Что делает человек в окне.
enum Decision {
    /// Ещё печатает.
    Undecided,
    /// Нажал Enter или «Готово».
    Entered,
    /// Нажал Esc или «Отмена».
    Cancelled,
}

/// Запрос, который сейчас редактируется, и введённый текст.
struct Editing {
    prompt: TextPrompt,
    text: String,
    /// Фокус в поле уже запрошен (при показе нового запроса).
    focus_requested: bool,
}

impl Editing {
    fn new(prompt: TextPrompt) -> Self {
        Self {
            text: prompt.initial_text.clone(),
            prompt,
            focus_requested: false,
        }
    }
}

/// Окно ввода текста.
#[derive(Default)]
pub struct PromptDialog {
    editing: Option<Editing>,
    /// Последняя ошибка ответа (показывается в окне, чтобы не пропасть в логе).
    last_error: Option<String>,
}

impl PromptDialog {
    /// Рисует окно, если приложение просит текст; применяет ответ человека.
    pub fn show(&mut self, context: &egui::Context, backend: &PanelBackend) {
        self.sync_with_board(backend);
        let Some(editing) = &mut self.editing else { return };
        let mut decision = Decision::Undecided;
        egui::Window::new(purpose_title(editing.prompt.purpose))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(context, |ui| {
                let char_limit = usize::try_from(editing.prompt.max_chars).unwrap_or(usize::MAX);
                let field = ui.add(
                    egui::TextEdit::singleline(&mut editing.text)
                        .char_limit(char_limit)
                        .desired_width(f32::INFINITY),
                );
                if !editing.focus_requested {
                    field.request_focus();
                    editing.focus_requested = true;
                }
                ui.label(format!(
                    "не больше {} символов; Enter — готово, Esc — отмена",
                    editing.prompt.max_chars
                ));
                ui.horizontal(|ui| {
                    if ui.button("Готово").clicked() {
                        decision = Decision::Entered;
                    }
                    if ui.button("Отмена").clicked() {
                        decision = Decision::Cancelled;
                    }
                });
                // Enter в поле снимает с него фокус, Esc — тоже; оба читаем по событию клавиши.
                if field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                    decision = Decision::Entered;
                }
                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    decision = Decision::Cancelled;
                }
                if let Some(error) = &self.last_error {
                    ui.colored_label(egui::Color32::LIGHT_RED, error);
                }
            });
        match decision {
            Decision::Undecided => {}
            Decision::Entered => {
                let text = self
                    .editing
                    .as_ref()
                    .map(|editing| editing.text.clone())
                    .unwrap_or_default();
                self.answer(backend, TextAnswer::Entered(text));
            }
            Decision::Cancelled => self.answer(backend, TextAnswer::Cancelled),
        }
    }

    /// Выравнивает редактируемый запрос с доской: новый запрос — новое окно, запрос закрыт агентом — окно убрано.
    fn sync_with_board(&mut self, backend: &PanelBackend) {
        match backend.host.session().and_then(|session| session.prompts.open_prompt()) {
            Some(open) if self.editing.as_ref().is_none_or(|editing| editing.prompt.id != open.id) => {
                self.last_error = None;
                self.editing = Some(Editing::new(open));
            }
            Some(_) => {}
            None => self.editing = None,
        }
    }

    /// Отвечает на запрос: снимает его с доски, сверяет номер и шлёт ответ приложению.
    fn answer(&mut self, backend: &PanelBackend, answer: TextAnswer) {
        let Some(shown) = self.editing.as_ref().map(|editing| editing.prompt.id) else {
            return;
        };
        let Some(session) = backend.host.session() else {
            self.editing = None;
            return;
        };
        match session.prompts.take_open_prompt() {
            Some(taken) if taken.id == shown => {
                self.editing = None;
                if let Err(error) = session.control.answer_text(taken.id, answer) {
                    tracing::error!(%error, "ответ на запрос ввода текста не принят");
                    self.last_error = Some(error.to_string());
                    // Окно закрылось, а ответ не принят: возвращаем запрос на экран, чтобы человек видел причину.
                    self.editing = Some(Editing::new(taken));
                }
            }
            Some(newer) => {
                // Пока человек печатал, приложение вытеснило запрос новым: ответ на старый номер устарел, а новый
                // запрос мы только что сняли с доски — показываем его, а не теряем.
                tracing::warn!(shown = ?shown, newer = ?newer.id, "запрос ввода текста вытеснен новым, пока шёл ввод");
                self.last_error = None;
                self.editing = Some(Editing::new(newer));
            }
            // Запрос уже закрыт (агент ответил раньше): отвечать некому.
            None => self.editing = None,
        }
    }
}

/// Заголовок окна по назначению текста.
fn purpose_title(purpose: TextPurpose) -> &'static str {
    match purpose {
        TextPurpose::NewPresetName => "Новый пресет: имя",
        TextPurpose::RenamePreset => "Переименование пресета",
        TextPurpose::VideoManualBitrateMbps => "Битрейт видео, Мбит/с",
        TextPurpose::VideoStabilizationSensitivity => "Чувствительность стабилизации, 0–100",
        TextPurpose::VideoAudioGainDb => "Усиление звука, дБ",
    }
}
