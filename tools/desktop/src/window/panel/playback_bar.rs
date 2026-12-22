//! Строка воспроизведения: где сцена сейчас, в каком темпе идёт, и кнопки «Пауза / Играть», «Шаг +1», «Повтор»,
//! «Сначала» и выбор скорости. У живого источника перемотки нет — и этих кнопок тоже.
//!
//! Панель ходит по настоящему времени всегда: это инструмент, а не приложение. Заморозки часов на ней нет (она нужна
//! для точных повторов командами), но замороженное командой время панель видит, и «Играть» размораживает.

use std::num::NonZeroU32;

use camera_source::{
    EndOfMaterial, PlaybackPace, PlaybackState, PlaybackStatus, PlaybackTransport, SpeedFactor, WarmUpState,
};

use crate::host::{AppHost, Session};

/// Скорости на кнопках; остальные задаются командой `speed`.
const SPEED_BUTTONS: [(f64, &str); 5] = [(0.25, "0,25×"), (0.5, "0,5×"), (1.0, "1×"), (2.0, "2×"), (4.0, "4×")];
/// Подпись предельного темпа.
const UNLIMITED_LABEL: &str = "Предел";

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
        if ui.button(play_label(&status)).clicked() {
            toggle_play(transport.as_ref(), &status);
        }
        if ui.button("Шаг +1").clicked() {
            step_one_frame(transport.as_ref(), &status);
        }
        if ui.button("Сначала").clicked() {
            transport.restart();
        }
        let mut repeat = status.at_end == EndOfMaterial::Repeat;
        if ui.checkbox(&mut repeat, "Повтор").changed() {
            let at_end = if repeat {
                EndOfMaterial::Repeat
            } else {
                EndOfMaterial::HoldLastFrame
            };
            *message = host.set_end_of_material(at_end).err().map(|error| error.to_string());
        }
    });
    ui.horizontal(|ui| {
        ui.label("Скорость:");
        for (pace, label) in pace_buttons() {
            if ui.selectable_label(status.pace == pace, label).clicked() {
                *message = transport.set_pace(pace).err().map(|error| error.to_string());
            }
        }
    });
    if let Some(error) = message {
        ui.colored_label(egui::Color32::LIGHT_RED, error.as_str());
    }
}

/// Кнопки скорости по порядку: множители и предел.
fn pace_buttons() -> impl Iterator<Item = (PlaybackPace, &'static str)> {
    SPEED_BUTTONS
        .into_iter()
        .filter_map(|(factor, label)| {
            SpeedFactor::new(factor)
                .ok()
                .map(|speed| (PlaybackPace::Speed(speed), label))
        })
        .chain([(PlaybackPace::Unlimited, UNLIMITED_LABEL)])
}

/// Стоит ли сцена по просьбе: тогда кнопка зовёт играть.
fn is_stopped_on_request(status: &PlaybackStatus) -> bool {
    status.paused || status.time_frozen
}

fn play_label(status: &PlaybackStatus) -> &'static str {
    if is_stopped_on_request(status) {
        "Играть"
    } else {
        "Пауза"
    }
}

/// Нажатие «Пауза / Играть». «Играть» снимает и заморозку, поставленную командой.
fn toggle_play(transport: &dyn PlaybackTransport, status: &PlaybackStatus) {
    if !is_stopped_on_request(status) {
        transport.pause();
        return;
    }
    if status.time_frozen {
        transport.unfreeze_time();
    }
    transport.resume();
}

/// «Шаг +1»: на стоящих часах это точный шаг, иначе — сдвиг стоп-кадра.
fn step_one_frame(transport: &dyn PlaybackTransport, status: &PlaybackStatus) {
    if status.time_frozen {
        transport.step_frozen();
    } else {
        transport.step_still(NonZeroU32::MIN);
    }
}

/// Состояние словами: виток, кадр, время, темп, частота, отставание, разгон.
fn status_lines(status: &PlaybackStatus) -> [String; 3] {
    let state = match status.state {
        PlaybackState::NotStarted => "приложение ещё не открыло камеру".to_owned(),
        PlaybackState::Playing => "идёт".to_owned(),
        PlaybackState::StillFrame => format!("стоп-кадр, повтор {}", status.still_repeats),
        PlaybackState::StoppedByApplication => "остановлено приложением".to_owned(),
        PlaybackState::HoldingLastFrame => {
            format!("конец: замерло на последнем кадре, повтор {}", status.still_repeats)
        }
    };
    let frozen = if status.time_frozen {
        " · время заморожено"
    } else {
        ""
    };
    let pace = match status.pace {
        PlaybackPace::Speed(speed) => format!("скорость {}×", speed.value()),
        PlaybackPace::Unlimited => "предельный темп".to_owned(),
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
        format!("Виток {} · {state}{frozen}", status.lap),
        format!(
            "Кадр {} из {} · {:.1} из {:.1} с",
            // Номер кадра в состоянии считается с нуля, человеку — с единицы.
            (status.frame + 1).min(status.frames_total),
            status.frames_total,
            seconds(status.frame),
            seconds(status.frames_total),
        ),
        format!(
            "{pace} · {:.1} из {:.0} к/с · отставание {:.0} мс · {warm_up}",
            status.delivered_fps, status.recorded_fps, status.lag_ms
        ),
    ]
}

#[cfg(test)]
#[path = "playback_bar_tests.rs"]
mod tests;
