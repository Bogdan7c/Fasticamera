//! Подготовка кадра в ячейку на стадии A: чтение буфера камеры через порт, сверка формы, копия + CRC, капля
//! полного ответа камеры.
//!
//! Чистая «середина» конвейера без состояния: поток кадров решает, ЧТО делать с неудачей (потеря рекордера или
//! отказ старта), а здесь только честно сказано, что вышло.

use raw_frame_stream::{CameraLossBeforeFrame, RawFrameLease};
use raw_series::scene::CameraLossBefore;
use raw_series::{BufferLayout, FrameStager, SeriesWriteError, StagedFrame};
use std::num::NonZeroU64;

use crate::ports::FrameBytesPort;

/// Что вышло из попытки подготовить кадр в ячейку.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameStaging {
    /// Кадр лежит в ячейке и готов к записи.
    Staged,
    /// Кадр прочитать нельзя или он не той формы; текст — для журнала и лога.
    Unreadable(String),
}

/// Читает буфер через порт и готовит кадр в ячейку. Форма буфера сверяется с раскладкой потока: кадр другой
/// формы (смена потока без события) не должен попасть в файл с чужими смещениями.
pub(crate) fn stage_through_port(
    port: &dyn FrameBytesPort,
    lease: &RawFrameLease,
    layout: &BufferLayout,
    stager: &FrameStager,
    cell: &mut StagedFrame,
) -> FrameStaging {
    let mut shape_problem: Option<String> = None;
    let mut stage_result: Option<Result<(), SeriesWriteError>> = None;
    let read = port.with_frame_bytes(lease, &mut |frame| {
        let same_shape = frame.bytes.len() as u64 == layout.buffer_bytes
            && frame.row_stride_bytes == layout.row_stride_bytes
            && frame.width == layout.width
            && frame.height == layout.height;
        if !same_shape {
            shape_problem = Some(format!(
                "буфер кадра {}×{} шаг {} Б ({} Б), а поток записан с {}×{} шаг {} Б ({} Б)",
                frame.width,
                frame.height,
                frame.row_stride_bytes,
                frame.bytes.len(),
                layout.width,
                layout.height,
                layout.row_stride_bytes,
                layout.buffer_bytes,
            ));
            return;
        }
        stage_result = Some(stager.stage_frame(frame.bytes, cell).map(|_| ()));
    });
    // Результат подготовки главнее ответа порта: если замыкание уже сработало, кадр либо лёг в ячейку, либо
    // подготовка его отвергла, и «ошибка чтения» продублировала бы причину. Ошибку порта после вызова
    // замыкания не глотаем: логируем.
    match (read, shape_problem, stage_result) {
        (read, None, Some(staged)) => {
            if let Err(failure) = read {
                tracing::warn!(
                    message = %failure.message,
                    "рекордер сцены: порт вернул ошибку ПОСЛЕ копии кадра, результат подготовки главнее"
                );
            }
            match staged {
                Ok(()) => FrameStaging::Staged,
                Err(error) => FrameStaging::Unreadable(error.to_string()),
            }
        }
        // Форма не совпала: замыкание ничего не готовило, кадр нечитаем.
        (_, Some(problem), _) => FrameStaging::Unreadable(problem),
        // Замыкание не вызывалось и порт сообщил об ошибке.
        (Err(failure), None, None) => FrameStaging::Unreadable(failure.message),
        (Ok(()), None, None) => FrameStaging::Unreadable("порт чтения буфера не вызвал замыкание".to_owned()),
    }
}

/// Кладёт в `out` полный ответ камеры на кадр (E97). Пусто — камера не прислала ответ к этому кадру.
pub(crate) fn collect_full_result(lease: &RawFrameLease, out: &mut Vec<u8>) {
    out.clear();
    if let Some(result) = lease.full_capture_result() {
        result.write_blob(out);
    }
}

/// Потеря камеры перед кадром — словарём формата сцены.
pub(crate) fn camera_loss_of(loss: CameraLossBeforeFrame) -> CameraLossBefore {
    match loss {
        CameraLossBeforeFrame::NotJudged => CameraLossBefore::NotJudged,
        CameraLossBeforeFrame::OnPace => CameraLossBefore::OnPace,
        CameraLossBeforeFrame::Lost { frames } => match NonZeroU64::new(frames) {
            Some(frames) => CameraLossBefore::Lost { frames },
            // Контракт потока: потеря «всегда ≥ 1». Ноль — «не судилось», а не «потеряно ноль».
            None => CameraLossBefore::NotJudged,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_loss_keeps_the_lost_frame_count_and_the_judged_state() {
        assert_eq!(
            camera_loss_of(CameraLossBeforeFrame::NotJudged),
            CameraLossBefore::NotJudged
        );
        assert_eq!(camera_loss_of(CameraLossBeforeFrame::OnPace), CameraLossBefore::OnPace);
        assert_eq!(
            camera_loss_of(CameraLossBeforeFrame::Lost { frames: 3 }),
            CameraLossBefore::Lost {
                frames: NonZeroU64::new(3).expect("3")
            }
        );
        assert_eq!(
            camera_loss_of(CameraLossBeforeFrame::Lost { frames: 0 }),
            CameraLossBefore::NotJudged,
            "нулевая потеря — не «потеряно ноль», а «не судилось»"
        );
    }
}
