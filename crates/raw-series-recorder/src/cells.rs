//! Ячейки конвейера: подготовленный кадр, пул ячеек одного потока.
//!
//! # Зачем
//! Копия кадра из буфера камеры + CRC (≈ 4 мс) и запись на накопитель (≈ 14 мс) идут в РАЗНЫХ потоках, и
//! между ними ходят ячейки: стадия A берёт свободную, готовит в ней кадр, отдаёт стадии B; стадия B пишет и
//! возвращает ячейку в пул. Скорость = максимум из двух стадий, а буфер камеры возвращается сразу после копии.
//!
//! # Поколения
//! Ячейка размечена под раскладку одного непрерывного потока. При смене потока (объектив, переворот, перезапуск) пул
//! начинает новое поколение, а ячейки остаются ТЕМИ ЖЕ: ячейка прежнего поколения размечается заново в момент выдачи.
//! Подсунуть кадр одной раскладки в ячейку другой без разметки нельзя: писатель отверг бы ячейку, а размер мог бы и
//! совпасть.
//!
//! Новую память посреди сцены брать нельзя: система выдаёт её страницами при первой записи, и копия кадра дорожает с
//! 5 до 40–90 мс. Шесть таких кадров подряд — около 300 мс, а очередь держит 133 (замер на телефоне 19.12.2026: обмен
//! с тёплой камерой, где паузы между кадрами нет, кончал сцену потерей рекордера).

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use raw_series::{FrameStager, StagedFrame};

/// Кадр, подготовленный к записи: ячейка с байтами и (если камера прислала) капля полного ответа.
pub(crate) struct PreparedFrame {
    generation: u32,
    pub(crate) cell: StagedFrame,
    /// Полный ответ камеры (E97). Буфер переиспользуется вместе с ячейкой: 170 КБ на кадр без выделений.
    pub(crate) raw_result: Vec<u8>,
}

impl PreparedFrame {
    /// Каплю кладут в буфер ячейки, пустая капля — «капли нет» (писатель пустую не принимает).
    pub(crate) fn raw_result(&self) -> Option<&[u8]> {
        (!self.raw_result.is_empty()).then_some(self.raw_result.as_slice())
    }
}

/// Запас памяти ячейки — такая доля шага записи первого потока. Камеры одного телефона отличаются на единицы
/// процентов (основная 15,7 МБ, сверхширик 15,1 МБ), и сцена, начатая на меньшей, должна принять большую без нового
/// выделения. Нетронутый запас физической памяти не занимает.
const HEADROOM_SHARE_OF_STEP: u64 = 4;

/// Что вернула попытка взять свободную ячейку.
pub(crate) enum CellPoll {
    Cell(PreparedFrame),
    /// За отведённое время ни одна ячейка не вернулась.
    Pending,
    /// Стадия B остановилась: ячейки не вернутся.
    WriterStopped,
}

/// Пул ячеек одного потока. Живёт в потоке стадии A; стадия B получает только отправителя возврата.
pub(crate) struct CellPool {
    generation: u32,
    stager: FrameStager,
    /// Ячейки, лежащие в самом пуле: ещё не выданные и возвращённые без записи. Поколение у них может быть прежним.
    ready: Vec<PreparedFrame>,
    returned: Receiver<PreparedFrame>,
    /// Сколько ячеек пришлось выделить заново: новая раскладка не поместилась в прежнюю память.
    reallocated: u64,
}

impl CellPool {
    /// Создаёт пул из `cell_count` ячеек под раскладку `stager`; второй результат — отправитель, которым
    /// стадия B возвращает ячейки.
    pub(crate) fn new(stager: FrameStager, cell_count: usize) -> (Self, Sender<PreparedFrame>) {
        let (return_to, returned) = channel();
        let ready = (0..cell_count)
            .map(|_| PreparedFrame {
                generation: 0,
                cell: new_cell(&stager),
                raw_result: Vec::new(),
            })
            .collect();
        let pool = Self {
            generation: 0,
            stager,
            ready,
            returned,
            reallocated: 0,
        };
        (pool, return_to)
    }

    pub(crate) fn stager(&self) -> &FrameStager {
        &self.stager
    }

    /// Поток сменился: новая раскладка, новое поколение. Ячейки остаются прежними, под новую раскладку каждая
    /// размечается при выдаче — и те, что лежат в пуле, и те, что вернутся от стадии B позже.
    pub(crate) fn begin_generation(&mut self, stager: FrameStager) {
        self.generation += 1;
        self.stager = stager;
    }

    /// Возвращает в пул ячейку, которую не отдали на запись (кадр не понадобился).
    pub(crate) fn put_back(&mut self, frame: PreparedFrame) {
        self.ready.push(frame);
    }

    /// Сколько ячеек выделено заново с прошлого вопроса.
    pub(crate) fn take_reallocated(&mut self) -> u64 {
        std::mem::take(&mut self.reallocated)
    }

    /// Приводит ячейку к текущей раскладке.
    fn fit(&mut self, frame: PreparedFrame) -> PreparedFrame {
        if frame.generation == self.generation {
            return frame;
        }
        let PreparedFrame { cell, raw_result, .. } = frame;
        let cell = self.stager.adopt_cell(cell).unwrap_or_else(|_too_small| {
            self.reallocated += 1;
            new_cell(&self.stager)
        });
        PreparedFrame {
            generation: self.generation,
            cell,
            raw_result,
        }
    }

    /// Ждёт свободную ячейку текущего поколения не дольше `wait` (`Duration::ZERO` — без ожидания).
    pub(crate) fn take(&mut self, wait: Duration) -> CellPoll {
        if let Some(frame) = self.ready.pop() {
            return CellPoll::Cell(self.fit(frame));
        }
        match self.returned.recv_timeout(wait) {
            Ok(frame) => CellPoll::Cell(self.fit(frame)),
            Err(RecvTimeoutError::Timeout) => CellPoll::Pending,
            Err(RecvTimeoutError::Disconnected) => CellPoll::WriterStopped,
        }
    }
}

fn new_cell(stager: &FrameStager) -> StagedFrame {
    let headroom = stager.record_bytes() / HEADROOM_SHARE_OF_STEP;
    stager.new_cell_with_headroom(usize::try_from(headroom).unwrap_or(0))
}
