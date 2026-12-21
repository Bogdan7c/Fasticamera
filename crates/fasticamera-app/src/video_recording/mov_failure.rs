//! Отказ цикла Rust-муксера: что сломалось (накопитель отсоединён или всё остальное) и как это называется в
//! журнале. Вынесено из `mov_session.rs` (файл подошёл к пределу размера) без изменения логики.

use frame_journal::record::StaticLabel;
use shell_contract::video_recorder::VideoRecorderFailure;
use video_output::{MovMuxerError, StorageIoFailureKind, classify_io_error};

pub(super) enum MuxLoopFailure {
    UsbDisconnected(String),
    Other(String),
}

impl MuxLoopFailure {
    /// Метка причины отказа муксера для журнала «чёрный ящик» (`muxer_failure.reason`).
    pub(super) fn journal_label(&self) -> StaticLabel {
        StaticLabel::new(match self {
            Self::UsbDisconnected(_) => "usb_disconnected",
            Self::Other(_) => "muxer_error",
        })
    }

    pub(super) fn from_mux_error(err: &MovMuxerError, failure_code: u8) -> Self {
        if failure_code == 1 {
            return Self::UsbDisconnected(err.to_string());
        }
        if let MovMuxerError::Io(io_err) = err
            && classify_io_error(io_err) == StorageIoFailureKind::Disconnected
        {
            return Self::UsbDisconnected(io_err.to_string());
        }
        Self::Other(err.to_string())
    }
}

pub(super) fn failure_from_recorder(err: &VideoRecorderFailure) -> MuxLoopFailure {
    match err {
        VideoRecorderFailure::UsbDisconnected { reason } => MuxLoopFailure::UsbDisconnected(reason.clone()),
        other => MuxLoopFailure::Other(other.to_string()),
    }
}
