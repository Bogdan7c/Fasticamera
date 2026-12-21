//! Тепло и питание: на ПК этих служб Android нет, они отвечают «не подключено» с записью.

use shell_contract::power::battery_state::BatteryState;
use shell_contract::power::{
    BatterySample, BatterySampleSource, BatteryStateError, BatteryStateSource, CurrentNowUnit, PowerSampling,
    PowerSamplingRequest, PowerSource, PowerSourceError,
};
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};

use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Заглушка `ThermalSource`: статус — ошибка «недоступен», запас — `Unavailable`.
pub struct DesktopThermal {
    journal: RunJournal,
}

impl DesktopThermal {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl ThermalSource for DesktopThermal {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        self.journal
            .record(StubService::Thermal, "current_status", "", StubOutcome::Unsupported);
        Err(ThermalSourceError::Unavailable(
            "теплового сервиса Android на ПК нет".to_owned(),
        ))
    }

    fn headroom(&self, forecast: HeadroomForecast) -> ThermalHeadroom {
        let detail = format!("прогноз на {} мс", forecast.horizon().as_millis());
        self.journal
            .record(StubService::Thermal, "headroom", &detail, StubOutcome::Unsupported);
        ThermalHeadroom::Unavailable
    }
}

/// Источники питания ПК: опрос тока не запускается, батарея «не подключена».
pub struct DesktopPowerSources {
    journal: RunJournal,
}

impl DesktopPowerSources {
    pub fn new(journal: RunJournal) -> Self {
        Self { journal }
    }
}

impl PowerSource for DesktopPowerSources {
    fn start_sampling(&self, _request: PowerSamplingRequest) -> Result<PowerSampling, PowerSourceError> {
        self.journal
            .record(StubService::Power, "start_sampling", "", StubOutcome::Unsupported);
        Err(PowerSourceError::Unavailable {
            reason: "опроса питания на ПК нет".to_owned(),
        })
    }
}

impl BatteryStateSource for DesktopPowerSources {
    fn battery_state_now(&self) -> Result<BatteryState, BatteryStateError> {
        self.journal
            .record(StubService::Battery, "battery_state_now", "", StubOutcome::Unsupported);
        Err(BatteryStateError::NotAttached)
    }
}

impl BatterySampleSource for DesktopPowerSources {
    fn battery_sample_now(&self, _current_now_unit: CurrentNowUnit) -> Result<BatterySample, BatteryStateError> {
        self.journal
            .record(StubService::Battery, "battery_sample_now", "", StubOutcome::Unsupported);
        Err(BatteryStateError::NotAttached)
    }
}
