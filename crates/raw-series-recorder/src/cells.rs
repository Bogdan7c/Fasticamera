//! Ячейки конвейера: подготовленный кадр, пул ячеек одного потока.
//!
//! # Зачем
//! Копия кадра из буфера камеры + CRC (≈ 4 мс) и запись на накопитель (≈ 14 мс) идут в РАЗНЫХ потоках, и
//! между ними ходят ячейки: стадия A берёт свободную, готовит в ней кадр, отдаёт стадии B; стадия B пишет и
//! возвращает ячейку в пул. Скорость = максимум из двух стадий, а буфер камеры возвращается сразу после копии.
//!
//! # Поколения
//! Ячейка рассчитана на раскладку одного непрерывного потока. При смене потока (объектив, перезапуск) пул
//! начинает новое поколение: ячейки прежнего поколения выбрасываются, в том числе те, что вернутся из
//! стадии B позже. Подсунуть кадр одной раскладки в ячейку другой нельзя: писатель отверг бы ячейку, а размер
//! мог бы и совпасть.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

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
    cell_count: usize,
    /// Свежие ячейки текущего поколения, ещё не отданные.
    ready: Vec<PreparedFrame>,
    returned: Receiver<PreparedFrame>,
}

impl CellPool {
    /// Создаёт пул из `cell_count` ячеек под раскладку `stager`; второй результат — отправитель, которым
    /// стадия B возвращает ячейки.
    pub(crate) fn new(stager: FrameStager, cell_count: usize) -> (Self, Sender<PreparedFrame>) {
        let (return_to, returned) = channel();
        let mut pool = Self {
            generation: 0,
            stager,
            cell_count,
            ready: Vec::new(),
            returned,
        };
        pool.fill_ready();
        (pool, return_to)
    }

    fn fill_ready(&mut self) {
        self.ready = (0..self.cell_count)
            .map(|_| PreparedFrame {
                generation: self.generation,
                cell: self.stager.new_cell(),
                raw_result: Vec::new(),
            })
            .collect();
    }

    pub(crate) fn stager(&self) -> &FrameStager {
        &self.stager
    }

    /// Поток сменился: новая раскладка, новое поколение. Прежние ячейки, лежащие в пуле, выбрасываются,
    /// а возвращённые позже узнаются по поколению и выбрасываются при выдаче.
    pub(crate) fn begin_generation(&mut self, stager: FrameStager) {
        self.generation += 1;
        self.stager = stager;
        self.fill_ready();
    }

    /// Возвращает в пул ячейку, которую не отдали на запись (кадр не понадобился). Ячейку старого
    /// поколения выбрасывает.
    pub(crate) fn put_back(&mut self, frame: PreparedFrame) {
        if frame.generation == self.generation {
            self.ready.push(frame);
        }
    }

    /// Ждёт свободную ячейку текущего поколения не дольше `wait` (`Duration::ZERO` — без ожидания).
    pub(crate) fn take(&mut self, wait: Duration) -> CellPoll {
        if let Some(frame) = self.ready.pop() {
            return CellPoll::Cell(frame);
        }
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.returned.recv_timeout(left) {
                Ok(frame) if frame.generation == self.generation => return CellPoll::Cell(frame),
                // Ячейка прежней раскладки: пул под неё больше не рассчитан, она просто освобождается.
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return CellPoll::Pending,
                Err(RecvTimeoutError::Disconnected) => return CellPoll::WriterStopped,
            }
        }
    }
}
