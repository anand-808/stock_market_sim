//! Settings shared by every module (config.py).

use chrono::NaiveTime;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    // Market session, in the market's local clock.
    pub market_open: NaiveTime,
    pub market_close: NaiveTime,
    pub utc_shift_minutes: i32,

    // Data logger.
    pub capture_interval_minutes: i64,
    pub eod_capture_delay_minutes: i64,
    pub gap_tolerance_factor: f64,
    pub capture_retries: i64,
    pub capture_retry_pause_seconds: f64,
    pub min_strikes_per_frame: i64,
    pub sqlite_path: String,
    pub pre_close_time: NaiveTime,
    pub post_open_minutes: i64,
    pub parquet_dir: String,

    // History tab.
    pub record_interval_minutes: i64,
    pub history_interval_minutes: i64,
    pub history_recent_days: i64,
    pub history_strikes_each_side: i64,
    pub history_autofetch_at: NaiveTime,

    // Pricing engine.
    pub carry_rate: f64,
    pub carry_yield: f64,
    pub year_days: f64,
    pub iv_floor: f64,
    pub iv_ceiling: f64,
    pub curve_degree: i64,
    pub curve_min_points: i64,
    pub curve_min_value: f64,

    // Units.
    pub unit_multiple: i64,
    pub strike_step: f64,

    // Margin estimate (scenario scan).
    pub scan_move_pct: f64,
    pub scan_iv_shift: f64,
    pub extreme_move_multiple: f64,
    pub extreme_weight: f64,
    pub exposure_pct: f64,

    // Simulated order costs.
    pub fee_per_order: f64,
    pub levy_pct: f64,
    pub slippage_points: f64,
}

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            market_open: hm(9, 15),
            market_close: hm(15, 30),
            utc_shift_minutes: 330,
            capture_interval_minutes: 3,
            eod_capture_delay_minutes: 5,
            gap_tolerance_factor: 2.0,
            capture_retries: 3,
            capture_retry_pause_seconds: 5.0,
            min_strikes_per_frame: 10,
            // a Bank Nifty desk keeps its own database, so the two indices' days never mix
            sqlite_path: if crate::underlyings::active().is_nifty() { "data/telemetry.db".into() } else { "data/telemetry_banknifty.db".into() },
            pre_close_time: hm(15, 25),
            post_open_minutes: 2,
            parquet_dir: "data/parquet".into(),
            record_interval_minutes: 5,
            history_interval_minutes: 5,
            history_recent_days: 5,
            history_strikes_each_side: 20,
            history_autofetch_at: hm(18, 45),
            carry_rate: 0.065,
            carry_yield: 0.0,
            year_days: 365.0,
            iv_floor: 1e-4,
            iv_ceiling: 5.0,
            curve_degree: 2,
            curve_min_points: 5,
            curve_min_value: 1.0,
            unit_multiple: crate::underlyings::active().unit_multiple(),
            strike_step: crate::underlyings::active().strike_step,
            scan_move_pct: 0.06,
            scan_iv_shift: 0.04,
            extreme_move_multiple: 2.0,
            extreme_weight: 0.35,
            exposure_pct: 0.02,
            fee_per_order: 20.0,
            levy_pct: 0.001,
            slippage_points: 0.05,
        }
    }
}

pub fn parse_clock(text: &str) -> Result<NaiveTime, String> {
    let t = text.trim();
    // Python writes "HH:MM" in settings files but str(time) ("HH:MM:SS") in saved
    // sessions; accept both (seconds must be whole).
    let bad = || format!("bad clock time {t:?}");
    let mut parts = t.split(':');
    let h: u32 = parts.next().ok_or_else(bad)?.trim().parse().map_err(|_| bad())?;
    let m: u32 = parts.next().ok_or_else(bad)?.trim().parse().map_err(|_| bad())?;
    let s: u32 = match parts.next() { Some(x) => x.trim().parse().map_err(|_| bad())?, None => 0 };
    if parts.next().is_some() { return Err(bad()); }
    NaiveTime::from_hms_opt(h, m, s).ok_or_else(bad)
}

impl Settings {
    /// `Settings.from_json(path)`.
    pub fn from_json(path: impl AsRef<Path>) -> Result<Settings, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Settings::default().replaced(&v)
    }

    /// `dataclasses.replace(self, **obj)` with JSON values.
    pub fn replaced(&self, v: &Value) -> Result<Settings, String> {
        let obj = v.as_object().ok_or("settings must be a JSON object")?;
        let mut s = self.clone();
        let mut unknown = vec![];
        for (k, val) in obj {
            let f = || val.as_f64().ok_or_else(|| format!("{k} must be a number"));
            let i = || val.as_i64().or_else(|| val.as_f64().map(|x| x as i64)).ok_or_else(|| format!("{k} must be a number"));
            let t = || match val {
                Value::String(x) => parse_clock(x),
                _ => Err(format!("{k} must be \"HH:MM\"")),
            };
            match k.as_str() {
                "market_open" => s.market_open = t()?,
                "market_close" => s.market_close = t()?,
                "utc_shift_minutes" => s.utc_shift_minutes = i()? as i32,
                "capture_interval_minutes" => s.capture_interval_minutes = i()?,
                "eod_capture_delay_minutes" => s.eod_capture_delay_minutes = i()?,
                "gap_tolerance_factor" => s.gap_tolerance_factor = f()?,
                "capture_retries" => s.capture_retries = i()?,
                "capture_retry_pause_seconds" => s.capture_retry_pause_seconds = f()?,
                "min_strikes_per_frame" => s.min_strikes_per_frame = i()?,
                "sqlite_path" => s.sqlite_path = val.as_str().unwrap_or_default().to_string(),
                "pre_close_time" => s.pre_close_time = t()?,
                "post_open_minutes" => s.post_open_minutes = i()?,
                "parquet_dir" => s.parquet_dir = val.as_str().unwrap_or_default().to_string(),
                "record_interval_minutes" => s.record_interval_minutes = i()?,
                "history_interval_minutes" => s.history_interval_minutes = i()?,
                "history_recent_days" => s.history_recent_days = i()?,
                "history_strikes_each_side" => s.history_strikes_each_side = i()?,
                "history_autofetch_at" => s.history_autofetch_at = t()?,
                "carry_rate" => s.carry_rate = f()?,
                "carry_yield" => s.carry_yield = f()?,
                "year_days" => s.year_days = f()?,
                "iv_floor" => s.iv_floor = f()?,
                "iv_ceiling" => s.iv_ceiling = f()?,
                "curve_degree" => s.curve_degree = i()?,
                "curve_min_points" => s.curve_min_points = i()?,
                "curve_min_value" => s.curve_min_value = f()?,
                "unit_multiple" => s.unit_multiple = i()?,
                "strike_step" => s.strike_step = f()?,
                "scan_move_pct" => s.scan_move_pct = f()?,
                "scan_iv_shift" => s.scan_iv_shift = f()?,
                "extreme_move_multiple" => s.extreme_move_multiple = f()?,
                "extreme_weight" => s.extreme_weight = f()?,
                "exposure_pct" => s.exposure_pct = f()?,
                "fee_per_order" => s.fee_per_order = f()?,
                "levy_pct" => s.levy_pct = f()?,
                "slippage_points" => s.slippage_points = f()?,
                _ => unknown.push(k.clone()),
            }
        }
        if !unknown.is_empty() {
            unknown.sort();
            return Err(format!("unknown settings: {unknown:?}"));
        }
        Ok(s)
    }
}

/// `DEFAULT` in config.py.
pub fn default_settings() -> &'static Settings {
    static D: once_cell::sync::Lazy<Settings> = once_cell::sync::Lazy::new(Settings::default);
    &D
}
