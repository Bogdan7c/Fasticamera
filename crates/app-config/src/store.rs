//! `SettingsStore` — единственный владелец настроек в памяти и их файла.
//!
//! Границы:
//! - поток рендера зовёт `snapshot`, `apply`, `remember_shooting`, `restored_shooting`: короткая
//!   блокировка памяти, диск не трогается; запись уходит в поток `fasticamera-settings`;
//! - владелец состояния — `State` под одним замком; замок записи (ящик) берётся только ВНУТРИ него,
//!   поток записи замок состояния не берёт — взаимной блокировки нет;
//! - номер поколения растёт только от принятых изменений значений; предупреждения его не меняют;
//! - видео «умолчание + быстрый выбор» (решение 09.12.2026): при открытии и перед каждой записью настройки
//!   приводятся к состоянию запуска (`AppSettings::prepare_video_for_launch`) — группы с `Preserve = Reset`
//!   берут умолчания, фонарик `Off`. В памяти сессии живые значения остаются как есть.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use settings_contract::{
    AppSettings, PersistenceState, RestoredShooting, SaveRefusal, SettingChange, SettingRejected, SettingsSnapshot,
    SettingsWarning, ShootingMemory,
};

use crate::apply::{ApplyEffect, apply_change};
use crate::config::{ConfigError, LaunchPins, StoreConfig, StoreMode};
use crate::document::{ImportMarkers, SettingsContent};
use crate::file::{CorruptionReason, LOG_TARGET, ReadResult, SettingsFile};
use crate::legacy::{LegacyWhiteSource, import_legacy_white};
use crate::scene_settings::{SettingsDrift, SettingsJsonError, SettingsLeafChange, apply_settings_changes};
use crate::schema::SchemaPlan;
use crate::shooting::{RememberOutcome, ShootingStore};
use crate::writer::{FlushResult, PersistenceOutcome, SaveRequest, SettingsWriter};

/// Как прошла загрузка при открытии.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    /// Файла не было: умолчания.
    Fresh,
    /// Файл прочитан (`migrated_from` — исходная версия, если мигрировали).
    Loaded {
        /// Версия до миграции (`None` — миграция не понадобилась).
        migrated_from: Option<u32>,
    },
    /// Файл был испорчен и убран в карантин; работаем на умолчаниях.
    CorruptSetAside {
        /// Имя файла-карантина.
        quarantined_as: String,
    },
    /// Файл новее нашей версии: не тронут, запись запрещена, работаем на умолчаниях.
    NewerSchemaKeptUntouched {
        /// Версия в файле.
        found: u32,
        /// Наша версия.
        supported: u32,
    },
    /// Файл испорчен, но убрать его в сторону не удалось: не тронут, запись запрещена.
    QuarantineFailed,
    /// Файл не удалось прочитать: не тронут, запись запрещена.
    ReadFailed,
    /// Режим «только память»: диск не использовался.
    InMemory,
}

/// Исход `apply`.
#[derive(Debug, Clone)]
pub enum ChangeOutcome {
    /// Принято: новый снимок (поколение выросло на единицу), запись на диск запрошена.
    Applied(Arc<SettingsSnapshot>),
    /// Значение уже такое: ничего не изменилось и не пишется.
    AlreadyInState,
    /// Отвергнуто: состояние не тронуто.
    Rejected(SettingRejected),
}

/// Исход `apply_leaf_changes`.
#[derive(Debug, Clone)]
pub enum LeafChangeOutcome {
    /// Приняты все листья: новый снимок и запись на диск.
    Applied(Arc<SettingsSnapshot>),
    /// Все значения уже такие: ничего не изменилось.
    AlreadyInState,
    /// Хотя бы один лист не лёг (неизвестный путь или значение): не изменено НИЧЕГО, названо что именно.
    Rejected(Vec<SettingsDrift>),
}

/// Чем закончился `flush`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushOutcome {
    /// Всё принятое записано.
    Completed,
    /// Вышло время ожидания; запись продолжится в фоне.
    TimedOut,
    /// Записи на диск нет (режим памяти или запись запрещена): ждать нечего.
    NoWriter,
}

/// Результат открытия.
#[derive(Debug)]
pub struct OpenedSettings {
    /// Хранилище.
    pub store: SettingsStore,
    /// Как прошла загрузка.
    pub outcome: LoadOutcome,
}

/// Изменяемое состояние под замком.
struct State {
    snapshot: Arc<SettingsSnapshot>,
    shooting: ShootingStore,
    imported: ImportMarkers,
}

struct Inner {
    state: Mutex<State>,
    writer: Option<SettingsWriter>,
    /// Закрепления запуска: неизменны всю жизнь хранилища, в снимок и файл не входят.
    launch_pins: LaunchPins,
}

/// Хранилище настроек; дёшево клонируется (общее состояние внутри).
#[derive(Clone)]
pub struct SettingsStore {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SettingsStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SettingsStore").finish_non_exhaustive()
    }
}

/// Итог чтения файла при открытии до наложения прежнего выбора белого.
struct StartupLoad {
    content: SettingsContent,
    outcome: LoadOutcome,
    warnings: Vec<SettingsWarning>,
    /// `Some` — писать в файл нельзя.
    refusal: Option<SaveRefusal>,
    migrated_from: Option<u32>,
}

impl StartupLoad {
    fn defaults(outcome: LoadOutcome) -> Self {
        Self {
            content: SettingsContent::default(),
            outcome,
            warnings: Vec::new(),
            refusal: None,
            migrated_from: None,
        }
    }

    fn refused(outcome: LoadOutcome, refusal: SaveRefusal) -> Self {
        Self {
            refusal: Some(refusal),
            ..Self::defaults(outcome)
        }
    }
}

impl SettingsStore {
    /// Открывает хранилище в папке приложения.
    pub fn open(
        directory: &Path,
        config: &StoreConfig,
        legacy: LegacyWhiteSource,
    ) -> Result<OpenedSettings, ConfigError> {
        Self::open_with_schema(directory, config, legacy, SchemaPlan::PRODUCT)
    }

    /// То же с подставляемой схемой (тесты цепочки миграций).
    pub(crate) fn open_with_schema(
        directory: &Path,
        config: &StoreConfig,
        legacy: LegacyWhiteSource,
        schema: SchemaPlan,
    ) -> Result<OpenedSettings, ConfigError> {
        config.validate()?;
        let mut file = SettingsFile::new(directory, config, schema);
        let mut load = match config.mode {
            StoreMode::InMemory => StartupLoad::defaults(LoadOutcome::InMemory),
            StoreMode::File => load_from_file(&file, schema),
        };
        if let Some(version) = load.migrated_from {
            file.expect_backup_before_first_save(version);
        }

        // Прежний выбор белого переносим один раз; в режиме отказа записи — только в память сессии. Если память
        // белой в этом запуске недоступна, не переносим и отметку не ставим: перенос случится в запуске, где она есть.
        let marker_newly_set = match legacy {
            LegacyWhiteSource::UnavailableThisRun => false,
            LegacyWhiteSource::Available(choices) => {
                let first_import = !load.content.imported.legacy_white;
                if first_import {
                    if let Some(warning) = import_legacy_white(&mut load.content.settings, choices) {
                        load.warnings.push(warning);
                    }
                    load.content.imported.legacy_white = true;
                }
                first_import
            }
        };

        let writable = config.mode == StoreMode::File && load.refusal.is_none();
        let mut persistence = match (&load.refusal, config.mode) {
            (Some(refusal), _) => PersistenceState::SavesRefused(refusal.clone()),
            (None, StoreMode::InMemory) => PersistenceState::InMemoryOnly,
            (None, StoreMode::File) => PersistenceState::Saved,
        };
        let writer = if writable {
            let interval = Duration::from_millis(config.min_write_interval_ms);
            let flush_timeout = Duration::from_millis(config.flush_timeout_ms);
            match SettingsWriter::spawn(file, interval, flush_timeout) {
                Ok(writer) => Some(writer),
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, %error, "поток записи настроек не запустился");
                    persistence = PersistenceState::InMemoryOnly;
                    load.warnings.push(SettingsWarning::SaveFailed {
                        reason: error.to_string(),
                    });
                    None
                }
            }
        } else {
            None
        };

        // Запуск: живые видео-значения групп с `Reset` → умолчания, фонарик выключен (модуль `video_quick`).
        load.content.settings.prepare_video_for_launch();
        let shooting = ShootingStore::from_file(load.content.shooting, &load.content.settings.preserve);
        let state = State {
            snapshot: Arc::new(SettingsSnapshot {
                generation: settings_contract::SettingsGeneration::INITIAL,
                settings: load.content.settings,
                persistence,
                warnings: load.warnings,
            }),
            shooting,
            imported: load.content.imported,
        };
        let store = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(state),
                writer,
                launch_pins: config.launch_pins,
            }),
        };
        if marker_newly_set {
            // Отметку «перенесено» надо закрепить на диске сразу, иначе второе открытие перенесёт снова.
            store.queue_save(&mut store.lock_state());
        }
        Ok(OpenedSettings {
            store,
            outcome: load.outcome,
        })
    }

    /// Текущий снимок (дёшево: копируется только указатель).
    pub fn snapshot(&self) -> Arc<SettingsSnapshot> {
        Arc::clone(&self.lock_state().snapshot)
    }

    /// Значения, закреплённые параметрами запуска поверх настроек. Снимок и файл их не содержат: итог для получателя
    /// считает [`LaunchPins`] из значения снимка.
    pub fn launch_pins(&self) -> LaunchPins {
        self.inner.launch_pins
    }

    /// Применяет изменение. Диск не ждёт: проверка в памяти, новое поколение, запрос записи.
    pub fn apply(&self, change: SettingChange) -> ChangeOutcome {
        let mut state = self.lock_state();
        let mut settings = state.snapshot.settings.clone();
        match apply_change(&mut settings, change) {
            Err(rejected) => return ChangeOutcome::Rejected(rejected),
            Ok(ApplyEffect::Unchanged) => return ChangeOutcome::AlreadyInState,
            Ok(ApplyEffect::Changed) => {}
        }
        ChangeOutcome::Applied(self.publish(&mut state, settings))
    }

    /// Новое поколение настроек и запрос записи.
    fn publish(&self, state: &mut State, settings: AppSettings) -> Arc<SettingsSnapshot> {
        // Выключенный тумблер «Сохранять …» забывает своё значение сразу (инвариант памяти съёмки).
        state.shooting.forget_unpreserved(&settings.preserve);
        let snapshot = Arc::new(SettingsSnapshot {
            generation: state.snapshot.generation.next(),
            settings,
            ..(*state.snapshot).clone()
        });
        state.snapshot = Arc::clone(&snapshot);
        self.queue_save(state);
        snapshot
    }

    /// Меняет настройки по путям через точку (как в записи `settings_change` журнала): разбор тот же, что у файла
    /// настроек. Всё или ничего — чтобы опечатка в пути не выглядела применённой правкой.
    ///
    /// # Errors
    /// [`SettingsJsonError`]: настройки не переводятся в JSON и обратно.
    pub fn apply_leaf_changes(&self, changes: &[SettingsLeafChange]) -> Result<LeafChangeOutcome, SettingsJsonError> {
        let mut state = self.lock_state();
        let application = apply_settings_changes(&state.snapshot.settings, changes)?;
        if !application.drift.is_empty() {
            return Ok(LeafChangeOutcome::Rejected(application.drift));
        }
        if application.settings == state.snapshot.settings {
            return Ok(LeafChangeOutcome::AlreadyInState);
        }
        Ok(LeafChangeOutcome::Applied(
            self.publish(&mut state, application.settings),
        ))
    }

    /// Запоминает состояние съёмки по включённым тумблерам «Сохранять …». Поколение настроек не растёт:
    /// память съёмки — не пункт экрана настроек.
    pub fn remember_shooting(&self, memory: ShootingMemory) -> RememberOutcome {
        let mut state = self.lock_state();
        let preserve = state.snapshot.settings.preserve;
        let outcome = state.shooting.remember(memory, &preserve);
        if outcome == RememberOutcome::Stored {
            self.queue_save(&mut state);
        }
        outcome
    }

    /// Что вернуть фотокамере при запуске: только помнимые поля, у остальных `None` (умолчание).
    pub fn restored_shooting(&self) -> RestoredShooting {
        self.lock_state().shooting.restored()
    }

    /// Забирает исходы записей на диск (для диагностики). Неудачная запись попадает в предупреждения снимка
    /// (`SaveFailed`), удачная следующая — снимает его.
    pub fn drain_persistence_outcomes(&self) -> Vec<PersistenceOutcome> {
        let Some(writer) = &self.inner.writer else {
            return Vec::new();
        };
        let outcomes = writer.drain_outcomes();
        if let Some(last) = outcomes.last() {
            let mut state = self.lock_state();
            let mut warnings = state.snapshot.warnings.clone();
            warnings.retain(|warning| !matches!(warning, SettingsWarning::SaveFailed { .. }));
            if let PersistenceOutcome::Failed(failure) = last {
                warnings.push(SettingsWarning::SaveFailed {
                    reason: failure.to_string(),
                });
            }
            if warnings != state.snapshot.warnings {
                state.snapshot = Arc::new(SettingsSnapshot {
                    warnings,
                    ..(*state.snapshot).clone()
                });
            }
        }
        outcomes
    }

    /// Ждёт, пока принятые изменения будут записаны (ограничено `flush_timeout_ms`).
    pub fn flush(&self) -> FlushOutcome {
        match &self.inner.writer {
            None => FlushOutcome::NoWriter,
            Some(writer) => match writer.flush() {
                FlushResult::Completed => FlushOutcome::Completed,
                FlushResult::TimedOut => FlushOutcome::TimedOut,
            },
        }
    }

    /// Снимает паузу между записями для принятых, но ещё не записанных изменений и сразу возвращается.
    ///
    /// Не ждёт диск (в отличие от `flush`): безопасно звать из потока рендера/событий, например при уходе
    /// приложения в фон, когда процесс могут убить раньше, чем истечёт `min_write_interval_ms`. Без
    /// записи на диск (режим памяти) и без накопленных изменений ничего не делает.
    pub fn write_pending_now(&self) {
        if let Some(writer) = &self.inner.writer {
            writer.release_write_pause();
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Просит поток записи сохранить текущее состояние. Если потока нет в живых — честно сообщает в снимке.
    fn queue_save(&self, state: &mut State) {
        let Some(writer) = &self.inner.writer else {
            return;
        };
        // В файл живые видео-значения попадают только у групп с `Keep`, фонарик — всегда `Off`.
        let mut settings = state.snapshot.settings.clone();
        settings.prepare_video_for_launch();
        let content = SettingsContent {
            settings,
            shooting: state.shooting.stored(),
            imported: state.imported,
        };
        if writer.request_save(content) == SaveRequest::Unavailable {
            let mut warnings = state.snapshot.warnings.clone();
            warnings.push(SettingsWarning::SaveFailed {
                reason: "поток записи недоступен".to_owned(),
            });
            state.snapshot = Arc::new(SettingsSnapshot {
                persistence: PersistenceState::InMemoryOnly,
                warnings,
                ..(*state.snapshot).clone()
            });
        }
    }
}

/// Читает файл и раскладывает исход по случаям (порча → карантин, новее → не трогаем).
fn load_from_file(file: &SettingsFile, schema: SchemaPlan) -> StartupLoad {
    match file.read() {
        ReadResult::Missing => StartupLoad::defaults(LoadOutcome::Fresh),
        ReadResult::Loaded { content, migrated_from } => StartupLoad {
            content,
            outcome: LoadOutcome::Loaded { migrated_from },
            warnings: Vec::new(),
            refusal: None,
            migrated_from,
        },
        ReadResult::Newer { found } => {
            let supported = schema.current_version;
            tracing::warn!(target: LOG_TARGET, found, supported, "файл настроек новее нашей версии: не трогаем");
            let mut load = StartupLoad::refused(
                LoadOutcome::NewerSchemaKeptUntouched { found, supported },
                SaveRefusal::NewerSchema { found, supported },
            );
            load.warnings
                .push(SettingsWarning::NewerSchemaKeptUntouched { found, supported });
            load
        }
        ReadResult::Corrupt(reason) => quarantine_corrupt(file, &reason),
        ReadResult::Unreadable(reason) => {
            tracing::warn!(target: LOG_TARGET, %reason, "файл настроек не прочитан: запись запрещена");
            StartupLoad::refused(LoadOutcome::ReadFailed, SaveRefusal::ReadFailed)
        }
    }
}

/// Убирает испорченный файл в карантин; не вышло — запрещает запись, чтобы его не затереть.
fn quarantine_corrupt(file: &SettingsFile, reason: &CorruptionReason) -> StartupLoad {
    match file.quarantine() {
        Ok(quarantined_as) => {
            tracing::warn!(target: LOG_TARGET, %reason, %quarantined_as, "файл настроек испорчен и отложен в карантин");
            let mut load = StartupLoad::defaults(LoadOutcome::CorruptSetAside {
                quarantined_as: quarantined_as.clone(),
            });
            load.warnings
                .push(SettingsWarning::CorruptFileSetAside { quarantined_as });
            load
        }
        Err(failure) => {
            tracing::warn!(target: LOG_TARGET, %reason, %failure, "файл настроек испорчен и не отложен: запись запрещена");
            StartupLoad::refused(LoadOutcome::QuarantineFailed, SaveRefusal::QuarantineFailed)
        }
    }
}
