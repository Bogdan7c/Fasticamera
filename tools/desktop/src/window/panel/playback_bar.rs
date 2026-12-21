//! Строка воспроизведения: где сцена сейчас, в каком темпе идёт, кнопки «Повтор» и «Сначала».

use camera_source::{EndOfMaterial, PlaybackState, PlaybackStatus, WarmUpState};

use crate::host::{AppHost, Session};

/// Рисует строку воспроизведения. `message` — последняя ошибка кнопки, чтобы она не пропала в логе.
pub fn show(ui: &mut egui::Ui, host: &AppHost, session: &Session, message: &mut Option<String>) {
    let Some(transport) = &session.hooks.transport else {
        ui.label(if session.source.is_some() {
            "Источник живой: перемотки нет."
        } else {
            "Сцена не открыта: выберите её в списке."
        });
        return;
    };
    let status = transport.status();
    for line in status_lines(&status) {
        ui.label(line);
    }
    ui.horizontal(|ui| {
        let mut repeat = status.at_end == EndOfMaterial::Repeat;
        if ui.checkbox(&mut repeat, "Повтор").changed() {
            let at_end = if repeat {
                EndOfMaterial::Repeat
            } else {
                EndOfMaterial::HoldLastFrame
            };
            *message = host.set_end_of_material(at_end).err().map(|error| error.to_string());
        }
        if ui.button("Сначала").clicked() {
            transport.restart();
        }
    });
    if let Some(error) = message {
        ui.colored_label(egui::Color32::LIGHT_RED, error.as_str());
    }
}

/// Состояние словами: виток, кадр, время, частота, отставание, разгон.
fn status_lines(status: &PlaybackStatus) -> [String; 3] {
    let state = match status.state {
        PlaybackState::NotStarted => "приложение ещё не открыло камеру",
        PlaybackState::Playing => "идёт",
        PlaybackState::StoppedByApplication => "остановлено приложением",
        PlaybackState::HoldingLastFrame => "конец: замерло на последнем кадре",
    };
    let warm_up = match status.warm_up {
        WarmUpState::Unknown => "граница разгона не записана",
        WarmUpState::WarmingUp => "разгон: ещё не сравнимо",
        WarmUpState::Passed => "разгон пройден",
        WarmUpState::StartedMidway => "начато с середины: с телефоном не сравнимо",
    };
    // Время считается по записанной частоте: так оно совпадает с длительностью сцены в списке.
    let seconds = |frames: u64| {
        if status.recorded_fps > 0.0 {
            frames as f64 / status.recorded_fps
        } else {
            0.0
        }
    };
    [
        format!("Виток {} · {state}", status.lap),
        format!(
            "Кадр {} из {} · {:.1} из {:.1} с",
            // Номер кадра в состоянии считается с нуля, человеку — с единицы.
            (status.frame + 1).min(status.frames_total),
            status.frames_total,
            seconds(status.frame),
            seconds(status.frames_total),
        ),
        format!(
            "{:.1} из {:.0} к/с · отставание {:.0} мс · {warm_up}",
            status.delivered_fps, status.recorded_fps, status.lag_ms
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reads_in_plain_words() {
        let lines = status_lines(&PlaybackStatus {
            state: PlaybackState::Playing,
            lap: 2,
            frame: 59,
            frames_total: 120,
            recorded_fps: 30.0,
            delivered_fps: 28.5,
            lag_ms: 12.4,
            warm_up: WarmUpState::WarmingUp,
            at_end: EndOfMaterial::Repeat,
        });

        assert_eq!(lines[0], "Виток 2 · идёт");
        assert_eq!(lines[1], "Кадр 60 из 120 · 2.0 из 4.0 с");
        assert_eq!(lines[2], "28.5 из 30 к/с · отставание 12 мс · разгон: ещё не сравнимо");
    }
}
