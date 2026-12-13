//! Чистая арифметика сводки без Vulkan: сетка зон, имена полей, форма dispatch и карта «зона ↔ прямоугольник».
//!
//! # Формула зон (единая для шейдера, CPU и ПК-инструмента)
//! Рабочая группа `(gx, gy)` из `G = (groups_x, groups_y)` групп лежит в зоне
//! `column = gx * C / G.x`, `row = gy * R / G.y` (целочисленное деление; `C × R` — эффективная сетка).
//! Это значит, что зона `c` содержит группы `[ceil(c * G.x / C), ceil((c + 1) * G.x / C))`, а её прямоугольник в
//! единицах выхода стадии — эти колонки групп × размер группы, обрезанные размером выхода.
//! Сетка не может быть мельче числа групп по оси: эффективная сетка = запрошенная, урезанная до `G`.

use super::error::SummaryError;

/// Наибольшее число зон по одной оси (решение владельца FR34: выбор 4/8/16/32, предел 32×32; до FR34 было 16×16).
pub const SUMMARY_MAX_GRID_SIDE: u32 = 32;
/// Наибольшее число зон (`32 × 32`).
pub const SUMMARY_MAX_ZONES: usize = (SUMMARY_MAX_GRID_SIDE * SUMMARY_MAX_GRID_SIDE) as usize;
/// Наибольшее число полей на зону: буфер сводки выделяется под него один раз, смена сетки не перевыделяет.
pub const SUMMARY_MAX_FIELDS: usize = 12;
/// Слов заголовка буфера сводки: `[0]` колонки, `[1]` строки, `[2]` полей на зону, `[3..8]` — слова стадии
/// ([`SummaryStageWords`](super::SummaryStageWords)) (зеркало `SHADER_SUMMARY_HEADER_WORDS` в `shader_summary.glsl`).
pub const SUMMARY_HEADER_WORDS: usize = 8;
/// Слов стадии в заголовке (`[3..8]`): параметры, которые стадия передаёт своему шейдеру (зеркало
/// `SHADER_SUMMARY_STAGE_WORDS` в `shader_summary.glsl`).
pub const SUMMARY_STAGE_WORDS: usize = 5;
/// Номер первого слова стадии в заголовке.
pub const SUMMARY_FIRST_STAGE_WORD: usize = 3;
/// Смещение первого накопителя в словах (сразу за заголовком).
pub const SUMMARY_ACCUMULATOR_OFFSET_WORDS: usize = SUMMARY_HEADER_WORDS;

/// Сетка зон `columns × rows`, каждая ось `1..=32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SummaryGrid {
    columns: u32,
    rows: u32,
}

impl SummaryGrid {
    /// Сетка с проверкой пределов; вне `1..=32` — [`SummaryError::InvalidGrid`].
    pub fn new(columns: u32, rows: u32) -> Result<Self, SummaryError> {
        let in_limits = |side: u32| (1..=SUMMARY_MAX_GRID_SIDE).contains(&side);
        if in_limits(columns) && in_limits(rows) {
            Ok(Self { columns, rows })
        } else {
            Err(SummaryError::InvalidGrid {
                columns,
                rows,
                max: SUMMARY_MAX_GRID_SIDE,
            })
        }
    }

    /// Квадратная сетка `side × side`.
    pub fn square(side: u32) -> Result<Self, SummaryError> {
        Self::new(side, side)
    }

    /// Колонок.
    pub fn columns(self) -> u32 {
        self.columns
    }

    /// Строк.
    pub fn rows(self) -> u32 {
        self.rows
    }

    /// Зон всего.
    pub fn zone_count(self) -> usize {
        (self.columns * self.rows) as usize
    }
}

/// Как копится поле сводки внутри зоны. Вид известен и шейдеру (маска `SHADER_SUMMARY_MAX_FIELD_MASK`), и Rust-стороне:
/// от него зависит и сложение в шейдере, и раскодирование при чтении, и проверка переполнения суммы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryFieldKind {
    /// Сумма вкладов (`atomicAdd`). Сумма по зоне обязана помещаться в `u32` — это проверяет стадия.
    Sum,
    /// Наибольший вклад по зоне (`atomicMax`); зона без вкладов даёт 0. Переполнения нет по построению.
    Max,
    /// Наименьший вклад по зоне, не больше `cap`: шейдер копит `cap - min(value, cap)` как максимум, а чтение
    /// возвращает натуральное значение `cap - накопленное`. Зона без вкладов даёт `cap` («не меньше предела»).
    /// `cap` общая у шейдера и Rust (стадия держит её в одном месте).
    MinAtMost {
        /// Предел значения: меньше не бывает, больше — не различается.
        cap: u32,
    },
}

impl SummaryFieldKind {
    /// Копится ли поле максимумом (то есть его бит стоит в маске шейдера): `Max` и `MinAtMost`.
    pub const fn accumulates_by_maximum(self) -> bool {
        !matches!(self, Self::Sum)
    }

    /// Накопленное слово буфера → натуральное значение поля (для `MinAtMost` — разворот `cap - слово`).
    pub(super) const fn decode(self, accumulated: u32) -> u32 {
        match self {
            Self::Sum | Self::Max => accumulated,
            // Накопленное не превышает `cap` по построению; насыщающее вычитание защищает от порчи буфера.
            Self::MinAtMost { cap } => cap.saturating_sub(accumulated),
        }
    }
}

/// Имена полей сводки одной стадии: `1..=12` уникальных непустых имён в `snake_case`, плюс вид каждого поля.
///
/// Имена `'static`: их объявляет сама стадия константой, сводка хранит только ссылку (без выделения памяти).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryFields {
    names: &'static [&'static str],
    /// Вид каждого поля (`None` — все поля суммы, как у стадий до появления «максимума»).
    kinds: Option<&'static [SummaryFieldKind]>,
}

impl SummaryFields {
    /// Проверяет имена; нарушение — [`SummaryError::InvalidFields`] с причиной.
    pub fn new(names: &'static [&'static str]) -> Result<Self, SummaryError> {
        let invalid = |reason: String| SummaryError::InvalidFields { reason };
        if names.is_empty() || names.len() > SUMMARY_MAX_FIELDS {
            return Err(invalid(format!(
                "число полей {} вне 1..={SUMMARY_MAX_FIELDS}",
                names.len()
            )));
        }
        for (index, name) in names.iter().enumerate() {
            if !is_snake_case(name) {
                return Err(invalid(format!(
                    "имя {name:?} не snake_case (a-z, 0-9, _; начинается с буквы)"
                )));
            }
            if names[..index].contains(name) {
                return Err(invalid(format!("имя {name:?} повторяется")));
            }
        }
        Ok(Self { names, kinds: None })
    }

    /// Те же имена, но с видом каждого поля (`kinds[i]` — вид поля `names[i]`). Число видов обязано совпасть с числом
    /// имён; предел `cap` у `MinAtMost` — не нуль (иначе поле всегда пусто и бессмысленно).
    pub fn with_kinds(
        names: &'static [&'static str],
        kinds: &'static [SummaryFieldKind],
    ) -> Result<Self, SummaryError> {
        let fields = Self::new(names)?;
        if kinds.len() != names.len() {
            return Err(SummaryError::InvalidFields {
                reason: format!("видов полей {} при {} именах", kinds.len(), names.len()),
            });
        }
        if kinds
            .iter()
            .any(|kind| matches!(kind, SummaryFieldKind::MinAtMost { cap: 0 }))
        {
            return Err(SummaryError::InvalidFields {
                reason: "предел поля «минимум» не может быть нулём".to_owned(),
            });
        }
        Ok(Self {
            kinds: Some(kinds),
            ..fields
        })
    }

    /// Вид поля `index` (`Sum`, если виды не заданы или номер вне набора).
    pub fn kind(self, index: usize) -> SummaryFieldKind {
        self.kinds
            .and_then(|kinds| kinds.get(index).copied())
            .unwrap_or(SummaryFieldKind::Sum)
    }

    /// Маска полей, копящихся максимумом (бит `i` — поле `i`): значение `SHADER_SUMMARY_MAX_FIELD_MASK` шейдера.
    pub fn max_field_mask(self) -> u32 {
        (0..self.len())
            .filter(|&index| self.kind(index).accumulates_by_maximum())
            .fold(0_u32, |mask, index| mask | (1_u32 << index))
    }

    /// Имена по порядку полей (порядок = номер поля в шейдере).
    pub fn names(self) -> &'static [&'static str] {
        self.names
    }

    /// Число полей.
    pub fn len(self) -> usize {
        self.names.len()
    }

    /// Всегда `false`: пустой набор не создаётся. Метод есть ради соглашения Rust для типов с `len`.
    pub fn is_empty(self) -> bool {
        false
    }
}

/// `snake_case`: строчные латинские буквы, цифры и `_`, первая — буква, имя не заканчивается на `_`.
fn is_snake_case(name: &str) -> bool {
    let mut characters = name.chars();
    let starts_with_letter = characters.next().is_some_and(|first| first.is_ascii_lowercase());
    starts_with_letter
        && !name.ends_with('_')
        && name
            .chars()
            .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_')
}

/// Число рабочих групп dispatch по осям X и Y (Z сводке не нужен: зоны плоские).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupCount2d {
    /// Групп по X.
    pub x: u32,
    /// Групп по Y.
    pub y: u32,
}

/// Размер в единицах выхода стадии (пиксели, ячейки…): единицы задаёт стадия.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UnitExtent {
    /// По X.
    pub width: u32,
    /// По Y.
    pub height: u32,
}

/// Прямоугольник в единицах выхода стадии, полуоткрытый: `x0 <= x < x1`, `y0 <= y < y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UnitRect {
    /// Левая граница (включительно).
    pub x0: u32,
    /// Верхняя граница (включительно).
    pub y0: u32,
    /// Правая граница (исключительно).
    pub x1: u32,
    /// Нижняя граница (исключительно).
    pub y1: u32,
}

impl UnitRect {
    /// Число единиц в прямоугольнике.
    pub fn units(self) -> u64 {
        u64::from(self.x1 - self.x0) * u64::from(self.y1 - self.y0)
    }
}

/// Как dispatch стадии раскладывается по выходу: число групп, размер группы и размер выхода — всё в единицах
/// выхода стадии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SummaryDispatchShape {
    group_count: GroupCount2d,
    group_extent: UnitExtent,
    output_extent: UnitExtent,
}

impl SummaryDispatchShape {
    /// Проверяет, что группы покрывают выход РОВНО: все размеры ненулевые и каждая ось выхода лежит в
    /// `((groups - 1) * group_extent, groups * group_extent]` — последняя группа непуста и ничего не пропущено.
    /// Так прямоугольник любой зоны гарантированно непуст.
    pub fn new(
        group_count: GroupCount2d,
        group_extent: UnitExtent,
        output_extent: UnitExtent,
    ) -> Result<Self, SummaryError> {
        let invalid = |reason: String| SummaryError::InvalidShape { reason };
        let axis_ok = |groups: u32, group_size: u32, output: u32| -> bool {
            groups > 0
                && group_size > 0
                && output > 0
                && u64::from(output) <= u64::from(groups) * u64::from(group_size)
                && u64::from(output) > u64::from(groups - 1) * u64::from(group_size)
        };
        if !axis_ok(group_count.x, group_extent.width, output_extent.width) {
            return Err(invalid(format!(
                "по X групп {} × {} единиц не покрывают выход {} ровно",
                group_count.x, group_extent.width, output_extent.width
            )));
        }
        if !axis_ok(group_count.y, group_extent.height, output_extent.height) {
            return Err(invalid(format!(
                "по Y групп {} × {} единиц не покрывают выход {} ровно",
                group_count.y, group_extent.height, output_extent.height
            )));
        }
        Ok(Self {
            group_count,
            group_extent,
            output_extent,
        })
    }

    /// Групп dispatch.
    pub fn group_count(self) -> GroupCount2d {
        self.group_count
    }

    /// Размер одной группы в единицах выхода.
    pub fn group_extent(self) -> UnitExtent {
        self.group_extent
    }

    /// Размер выхода в единицах.
    pub fn output_extent(self) -> UnitExtent {
        self.output_extent
    }
}

/// Карта зон: эффективная сетка (запрошенная, урезанная до числа групп) + форма dispatch. Единственное место, где
/// живёт формула «зона ↔ прямоугольник»; CPU и ПК-инструмент берут границы только отсюда.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SummaryZoneMap {
    grid: SummaryGrid,
    shape: SummaryDispatchShape,
}

impl SummaryZoneMap {
    /// Строит карту: сетка `requested` урезается до числа групп по каждой оси (зона не может быть мельче одной группы).
    pub fn new(requested: SummaryGrid, shape: SummaryDispatchShape) -> Self {
        let columns = requested.columns().min(shape.group_count().x);
        let rows = requested.rows().min(shape.group_count().y);
        // `columns` и `rows` ≥ 1 (запрошенное ≥ 1, групп ≥ 1 по проверке формы) и ≤ 32 — конструктор не откажет.
        let grid = SummaryGrid { columns, rows };
        Self { grid, shape }
    }

    /// Эффективная сетка (именно она записывается в заголовок буфера и в запись журнала).
    pub fn effective_grid(&self) -> SummaryGrid {
        self.grid
    }

    /// Форма dispatch, по которой построена карта.
    pub fn shape(&self) -> SummaryDispatchShape {
        self.shape
    }

    /// Колонок в эффективной сетке.
    pub fn columns(&self) -> u32 {
        self.grid.columns
    }

    /// Строк в эффективной сетке.
    pub fn rows(&self) -> u32 {
        self.grid.rows
    }

    /// Зон в эффективной сетке.
    pub fn zone_count(&self) -> usize {
        self.grid.zone_count()
    }

    /// Номер зоны `(column, row)`; `None` — вне эффективной сетки.
    pub fn zone_index(&self, column: u32, row: u32) -> Option<usize> {
        (column < self.grid.columns && row < self.grid.rows).then(|| (row * self.grid.columns + column) as usize)
    }

    /// Прямоугольник зоны в единицах выхода; `None` — зоны нет в эффективной сетке.
    pub fn zone_rect(&self, column: u32, row: u32) -> Option<UnitRect> {
        self.zone_index(column, row)?;
        let (x0, x1) = axis_span(
            column,
            self.grid.columns,
            self.shape.group_count.x,
            self.shape.group_extent.width,
            self.shape.output_extent.width,
        );
        let (y0, y1) = axis_span(
            row,
            self.grid.rows,
            self.shape.group_count.y,
            self.shape.group_extent.height,
            self.shape.output_extent.height,
        );
        Some(UnitRect { x0, y0, x1, y1 })
    }

    /// Сколько единиц выхода в зоне с номером `zone` (площадь её прямоугольника); `None` — номер вне сетки.
    pub fn zone_units(&self, zone: usize) -> Option<u64> {
        let columns = self.grid.columns as usize;
        let column = u32::try_from(zone % columns).ok()?;
        let row = u32::try_from(zone / columns).ok()?;
        self.zone_rect(column, row).map(UnitRect::units)
    }

    /// Наибольшая площадь зоны: по ней стадия проверяет, что суммы с весом единицы не переполнят `u32`.
    pub fn max_zone_units(&self) -> u64 {
        (0..self.zone_count())
            .filter_map(|zone| self.zone_units(zone))
            .max()
            .unwrap_or(0)
    }
}

/// Границы зоны `index` из `zones` вдоль одной оси: группы `[ceil(index * groups / zones), ceil((index + 1) * groups /
/// zones))` × размер группы, правая граница обрезана размером выхода. Целые числа в `u64`: без округления с плавающей
/// точкой, формула ровно та же, что даёт шейдер (`group * zones / groups`).
fn axis_span(index: u32, zones: u32, groups: u32, group_size: u32, output: u32) -> (u32, u32) {
    let first_group = |zone: u32| (u64::from(zone) * u64::from(groups)).div_ceil(u64::from(zones));
    let start = first_group(index) * u64::from(group_size);
    let end = (first_group(index + 1) * u64::from(group_size)).min(u64::from(output));
    // Обе границы ≤ output (u32): start < output по проверке формы, end ≤ output по `min`.
    (
        u32::try_from(start.min(u64::from(output))).unwrap_or(output),
        u32::try_from(end).unwrap_or(output),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(groups: (u32, u32), group: (u32, u32), output: (u32, u32)) -> SummaryDispatchShape {
        SummaryDispatchShape::new(
            GroupCount2d {
                x: groups.0,
                y: groups.1,
            },
            UnitExtent {
                width: group.0,
                height: group.1,
            },
            UnitExtent {
                width: output.0,
                height: output.1,
            },
        )
        .unwrap()
    }

    #[test]
    fn grid_accepts_only_one_to_thirty_two_on_each_axis() {
        assert_eq!(SummaryGrid::new(4, 4).unwrap().zone_count(), 16);
        assert_eq!(SummaryGrid::new(16, 16).unwrap().zone_count(), 256);
        // Выбор владельца FR34: 4/8/16/32; 32×32 — предел и по зонам, и по размеру буфера.
        assert_eq!(SummaryGrid::new(32, 32).unwrap().zone_count(), SUMMARY_MAX_ZONES);
        assert_eq!(SUMMARY_MAX_ZONES, 1024);
        assert_eq!(SummaryGrid::square(8).unwrap(), SummaryGrid::new(8, 8).unwrap());
        for (columns, rows) in [(0, 4), (4, 0), (33, 4), (4, 33), (17 + 17, 1)] {
            assert!(
                matches!(SummaryGrid::new(columns, rows), Err(SummaryError::InvalidGrid { .. })),
                "{columns}×{rows}"
            );
        }
    }

    #[test]
    fn fields_reject_empty_too_many_duplicate_and_non_snake_case_names() {
        assert_eq!(SummaryFields::new(&["clipped_px", "luma_q1023_sum"]).unwrap().len(), 2);
        let too_many: &'static [&'static str] = &["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m"];
        let twelve = &too_many[..12];
        assert_eq!(SummaryFields::new(twelve).unwrap().len(), 12);
        for names in [
            &[][..],
            too_many,
            &["a", "a"][..],
            &[""][..],
            &["Clipped"][..],
            &["1px"][..],
            &["a-b"][..],
            &["trailing_"][..],
            &["пиксели"][..],
        ] {
            assert!(
                matches!(SummaryFields::new(names), Err(SummaryError::InvalidFields { .. })),
                "{names:?}"
            );
        }
    }

    #[test]
    fn field_kinds_give_the_shader_mask_and_decode_inverted_minimums() {
        static NAMES: [&str; 4] = ["count_sum", "peak_max", "floor_min", "other_sum"];
        static KINDS: [SummaryFieldKind; 4] = [
            SummaryFieldKind::Sum,
            SummaryFieldKind::Max,
            SummaryFieldKind::MinAtMost { cap: 100 },
            SummaryFieldKind::Sum,
        ];
        let fields = SummaryFields::with_kinds(&NAMES, &KINDS).unwrap();
        // Биты 1 и 2: «максимум» и «минимум» копятся максимумом; суммы — нет.
        assert_eq!(fields.max_field_mask(), 0b0110);
        assert_eq!(fields.kind(0), SummaryFieldKind::Sum);
        assert_eq!(fields.kind(2), SummaryFieldKind::MinAtMost { cap: 100 });
        // Имена без видов — все суммы, маска пуста (прежние стадии не меняются).
        let sums = SummaryFields::new(&NAMES).unwrap();
        assert_eq!(sums.max_field_mask(), 0);
        assert_eq!(sums.kind(1), SummaryFieldKind::Sum);
        // Раскодирование: сумма и максимум — как есть; минимум — `cap - накопленное`, пустая зона даёт `cap`.
        assert_eq!(SummaryFieldKind::Sum.decode(7), 7);
        assert_eq!(SummaryFieldKind::Max.decode(7), 7);
        let minimum = SummaryFieldKind::MinAtMost { cap: 100 };
        assert_eq!(minimum.decode(0), 100, "вкладов не было: «не меньше предела»");
        assert_eq!(minimum.decode(100 - 37), 37);
        assert_eq!(minimum.decode(100), 0);
        assert_eq!(
            minimum.decode(u32::MAX),
            0,
            "порча накопителя не даёт отрицательных значений"
        );
    }

    #[test]
    fn kinds_must_match_names_and_minimum_cap_must_be_positive() {
        static NAMES: [&str; 2] = ["a_px", "b_min"];
        static SHORT: [SummaryFieldKind; 1] = [SummaryFieldKind::Sum];
        static ZERO_CAP: [SummaryFieldKind; 2] = [SummaryFieldKind::Sum, SummaryFieldKind::MinAtMost { cap: 0 }];
        for kinds in [&SHORT[..], &ZERO_CAP[..]] {
            assert!(
                matches!(
                    SummaryFields::with_kinds(&NAMES, kinds),
                    Err(SummaryError::InvalidFields { .. })
                ),
                "{kinds:?}"
            );
        }
    }

    #[test]
    fn shape_must_cover_the_output_exactly() {
        let groups = GroupCount2d { x: 3, y: 2 };
        let group = UnitExtent { width: 8, height: 4 };
        // 3 группы по 8 покрывают выход шириной 17..=24; 2 группы по 4 — высотой 5..=8.
        for (width, height, fits) in [
            (24, 8, true),
            (17, 5, true),
            (16, 8, false),
            (25, 8, false),
            (24, 4, false),
        ] {
            let result = SummaryDispatchShape::new(groups, group, UnitExtent { width, height });
            assert_eq!(result.is_ok(), fits, "{width}×{height}");
        }
        assert!(
            SummaryDispatchShape::new(
                groups,
                UnitExtent { width: 0, height: 4 },
                UnitExtent { width: 1, height: 1 }
            )
            .is_err()
        );
        assert!(
            SummaryDispatchShape::new(GroupCount2d { x: 0, y: 1 }, group, UnitExtent { width: 1, height: 1 }).is_err()
        );
    }

    #[test]
    fn zone_rects_tile_the_output_without_gaps_or_overlap() {
        // Выход 100×60 при группах 8×4 (13×15 групп) и сетке 4×4: прямоугольники покрывают выход ровно один раз.
        let map = SummaryZoneMap::new(SummaryGrid::square(4).unwrap(), shape((13, 15), (8, 4), (100, 60)));
        let mut covered = vec![0_u8; 100 * 60];
        let mut total_units = 0_u64;
        for row in 0..map.rows() {
            for column in 0..map.columns() {
                let rect = map.zone_rect(column, row).unwrap();
                assert!(
                    rect.x0 < rect.x1 && rect.y0 < rect.y1,
                    "зона {column},{row} пуста: {rect:?}"
                );
                total_units += rect.units();
                for y in rect.y0..rect.y1 {
                    for x in rect.x0..rect.x1 {
                        covered[(y * 100 + x) as usize] += 1;
                    }
                }
            }
        }
        assert!(covered.iter().all(|&count| count == 1), "дыра или перекрытие зон");
        assert_eq!(total_units, 100 * 60);
    }

    #[test]
    fn zone_of_each_group_matches_the_shader_formula() {
        // То, что считает шейдер: column = gx * C / G.x. Группа из прямоугольника зоны обязана давать эту же зону.
        let groups = (13_u32, 15_u32);
        let map = SummaryZoneMap::new(SummaryGrid::new(5, 3).unwrap(), shape(groups, (8, 4), (100, 60)));
        for group_y in 0..groups.1 {
            for group_x in 0..groups.0 {
                let column = group_x * map.columns() / groups.0;
                let row = group_y * map.rows() / groups.1;
                let rect = map.zone_rect(column, row).unwrap();
                let (pixel_x, pixel_y) = (group_x * 8, group_y * 4);
                assert!(
                    (rect.x0..rect.x1).contains(&pixel_x) && (rect.y0..rect.y1).contains(&pixel_y),
                    "группа {group_x},{group_y} вне прямоугольника своей зоны {column},{row}: {rect:?}"
                );
            }
        }
    }

    #[test]
    fn effective_grid_is_clamped_to_group_counts() {
        // 16×16 запрошено, групп 3×2 — зон не больше, чем групп.
        let map = SummaryZoneMap::new(SummaryGrid::square(16).unwrap(), shape((3, 2), (8, 4), (24, 8)));
        assert_eq!((map.columns(), map.rows()), (3, 2));
        assert_eq!(map.zone_count(), 6);
        assert_eq!(
            map.zone_rect(0, 0),
            Some(UnitRect {
                x0: 0,
                y0: 0,
                x1: 8,
                y1: 4
            })
        );
        assert_eq!(
            map.zone_rect(2, 1),
            Some(UnitRect {
                x0: 16,
                y0: 4,
                x1: 24,
                y1: 8
            })
        );
        assert_eq!(map.zone_rect(3, 0), None, "зоны вне эффективной сетки нет");
        assert_eq!(map.zone_index(2, 1), Some(5));
        assert_eq!(map.zone_index(0, 2), None);
    }

    #[test]
    fn zone_units_and_max_follow_the_clipped_last_group() {
        // Ширина 20 при группе 8: три группы, последняя обрезана до 4 единиц.
        let map = SummaryZoneMap::new(SummaryGrid::new(3, 1).unwrap(), shape((3, 1), (8, 4), (20, 4)));
        assert_eq!(map.zone_units(0), Some(32));
        assert_eq!(map.zone_units(1), Some(32));
        assert_eq!(map.zone_units(2), Some(16));
        assert_eq!(map.zone_units(3), None);
        assert_eq!(map.max_zone_units(), 32);
    }
}
