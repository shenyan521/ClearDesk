//! Lightweight WinHTTP weather fetcher (Open-Meteo and wttr.in, using the configured city).
//! Runs strictly on a background thread with short timeouts and response caps so it never stalls
//! the UI or spawns external processes.

use crate::bindings::GetLastError;
use crate::wide::to_wide;
use pecofence_core::widgets::{WeatherConfig, WeatherLocation, WeatherSource};
use std::ffi::c_void;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct WeatherSnapshot {
    pub city: String,
    pub temp_c: f32,
    pub feels_like_c: f32,
    pub temp_max_c: Option<f32>,
    pub temp_min_c: Option<f32>,
    pub humidity: Option<u8>,
    pub wind_kmh: Option<f32>,
    pub weather_code: u16,
    pub is_day: bool,
    pub condition_text: String,
    pub icon_glyph: &'static str,
    pub updated_label: String,
    pub error: Option<String>,
}

impl Default for WeatherSnapshot {
    fn default() -> Self {
        Self {
            city: String::new(),
            temp_c: 0.0,
            feels_like_c: 0.0,
            temp_max_c: None,
            temp_min_c: None,
            humidity: None,
            wind_kmh: None,
            weather_code: 0,
            is_day: true,
            condition_text: "获取中…".into(),
            icon_glyph: "\u{E753}",
            updated_label: String::new(),
            error: None,
        }
    }
}

/// Maps WMO weather interpretation code to concise Chinese label + Segoe Fluent Icons glyph.
pub fn wmo_description(code: u16, is_day: bool) -> (&'static str, &'static str) {
    match code {
        0 => (
            if is_day { "晴" } else { "晴夜" },
            if is_day { "\u{E706}" } else { "\u{E708}" },
        ),
        1 => ("少云", if is_day { "\u{E706}" } else { "\u{E708}" }),
        2 => ("多云", "\u{E753}"),
        3 => ("阴", "\u{E753}"),
        45 | 48 => ("雾", "\u{E753}"),
        51 | 53 | 55 => ("毛毛雨", "\u{E9CA}"),
        56 | 57 => ("冻雨", "\u{E9CA}"),
        61 => ("小雨", "\u{E9CA}"),
        63 => ("中雨", "\u{E9CA}"),
        65 => ("大雨", "\u{E9CA}"),
        66 | 67 => ("冻雨", "\u{E9CA}"),
        71 => ("小雪", "\u{E9C8}"),
        73 => ("中雪", "\u{E9C8}"),
        75 | 77 => ("大雪", "\u{E9C8}"),
        80 | 81 | 82 => ("阵雨", "\u{E9CA}"),
        85 | 86 => ("阵雪", "\u{E9C8}"),
        95 => ("雷阵雨", "\u{E945}"),
        96 | 99 => ("雷暴冰雹", "\u{E945}"),
        _ => ("多云", "\u{E753}"),
    }
}

const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

enum WeatherRequestError {
    Connection { step: &'static str, code: u32 },
    Other(String),
}

impl From<String> for WeatherRequestError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for WeatherRequestError {
    fn from(message: &str) -> Self {
        Self::Other(message.to_owned())
    }
}

impl WeatherRequestError {
    fn message(self) -> String {
        match self {
            Self::Connection { step, code } => format!("{step} failed (WinHTTP {code})"),
            Self::Other(message) => message,
        }
    }

    fn can_retry_direct(&self) -> bool {
        // ERROR_WINHTTP_TIMEOUT, NAME_NOT_RESOLVED, CANNOT_CONNECT, CONNECTION_ERROR.
        matches!(self, Self::Connection { code: 12002 | 12007 | 12029 | 12030, .. })
    }
}

fn http_get_json_with_access(
    https: bool,
    host: &str,
    port: u16,
    path_and_query: &str,
    access_type: u32,
    timeout_ms: i32,
) -> Result<serde_json::Value, WeatherRequestError> {
    windows_core::link!("winhttp.dll" "system" fn WinHttpOpen(
        agent: *const u16,
        access_type: u32,
        proxy_name: *const u16,
        proxy_bypass: *const u16,
        flags: u32,
    ) -> *mut c_void);
    windows_core::link!("winhttp.dll" "system" fn WinHttpSetTimeouts(
        handle: *mut c_void,
        resolve: i32,
        connect: i32,
        send: i32,
        receive: i32,
    ) -> i32);
    windows_core::link!("winhttp.dll" "system" fn WinHttpConnect(
        session: *mut c_void,
        server_name: *const u16,
        port: u16,
        reserved: u32,
    ) -> *mut c_void);
    windows_core::link!("winhttp.dll" "system" fn WinHttpOpenRequest(
        connect: *mut c_void,
        verb: *const u16,
        object_name: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const *const u16,
        flags: u32,
    ) -> *mut c_void);
    windows_core::link!("winhttp.dll" "system" fn WinHttpSendRequest(
        request: *mut c_void,
        headers: *const u16,
        headers_len: u32,
        optional: *const c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32);
    windows_core::link!("winhttp.dll" "system" fn WinHttpReceiveResponse(
        request: *mut c_void,
        reserved: *mut c_void,
    ) -> i32);
    windows_core::link!("winhttp.dll" "system" fn WinHttpQueryHeaders(
        request: *mut c_void,
        info_level: u32,
        name: *const u16,
        buffer: *mut c_void,
        buffer_len: *mut u32,
        index: *mut u32,
    ) -> i32);
    windows_core::link!("winhttp.dll" "system" fn WinHttpQueryDataAvailable(
        request: *mut c_void,
        bytes_available: *mut u32,
    ) -> i32);
    windows_core::link!("winhttp.dll" "system" fn WinHttpReadData(
        request: *mut c_void,
        buffer: *mut c_void,
        to_read: u32,
        bytes_read: *mut u32,
    ) -> i32);
    windows_core::link!("winhttp.dll" "system" fn WinHttpCloseHandle(handle: *mut c_void) -> i32);

    struct Guard(*mut c_void);
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: valid WinHTTP handle owned by this guard.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let agent = to_wide("ClearDesk-Widget/1.0");
    // SAFETY: WinHTTP handles are validated for null and released via RAII guards.
    let session = unsafe {
        let h = WinHttpOpen(
            agent.as_ptr(),
            access_type,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if h.is_null() && access_type == WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        } else {
            h
        }
    };
    if session.is_null() {
        return Err(format!("WinHttpOpen failed ({})", unsafe { GetLastError() }).into());
    }
    let session = Guard(session);
    if unsafe {
        WinHttpSetTimeouts(
            session.0,
            timeout_ms,
            timeout_ms,
            timeout_ms.saturating_add(1000),
            timeout_ms.saturating_add(1000),
        )
    } == 0 {
        return Err(format!("WinHttpSetTimeouts failed ({})", unsafe { GetLastError() }).into());
    }

    let host_w = to_wide(host);
    let conn = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
    if conn.is_null() {
        return Err(WeatherRequestError::Connection { step: "WinHttpConnect", code: unsafe { GetLastError() } });
    }
    let conn = Guard(conn);

    let verb = to_wide("GET");
    let path_w = to_wide(path_and_query);
    let flags = if https { WINHTTP_FLAG_SECURE } else { 0 };
    let req = unsafe {
        WinHttpOpenRequest(
            conn.0,
            verb.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req.is_null() {
        return Err("创建请求失败".into());
    }
    let req = Guard(req);

    if unsafe { WinHttpSendRequest(req.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0) } == 0 {
        return Err(WeatherRequestError::Connection { step: "WinHttpSendRequest", code: unsafe { GetLastError() } });
    }
    if unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) } == 0 {
        return Err(WeatherRequestError::Connection { step: "WinHttpReceiveResponse", code: unsafe { GetLastError() } });
    }

    let mut status_code: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    let mut idx = 0u32;
    if unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status_code as *mut u32).cast(),
            &mut status_len,
            &mut idx,
        )
    } == 0 {
        return Err(format!("WinHttpQueryHeaders failed ({})", unsafe { GetLastError() }).into());
    }
    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP {status_code}").into());
    }

    let mut body = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let mut avail: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) } == 0 {
            return Err(format!("WinHttpQueryDataAvailable failed ({})", unsafe { GetLastError() }).into());
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(chunk.len());
        let mut read: u32 = 0;
        if unsafe { WinHttpReadData(req.0, chunk.as_mut_ptr().cast(), to_read as u32, &mut read) }
            == 0
        {
            return Err(format!("WinHttpReadData failed ({})", unsafe { GetLastError() }).into());
        }
        if read == 0 {
            return Err("天气响应提前结束".into());
        }
        if body.len() + read as usize > MAX_RESPONSE_BYTES {
            return Err("天气响应超出限制".into());
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }

    serde_json::from_slice(&body).map_err(|e| format!("解析天气数据失败: {e}").into())
}

fn http_get_json(https: bool, host: &str, port: u16, path_and_query: &str) -> Result<serde_json::Value, String> {
    http_get_json_with_access(
        https,
        host,
        port,
        path_and_query,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        5000,
    )
    .or_else(|error| {
        if !error.can_retry_direct() {
            return Err(error);
        }
        http_get_json_with_access(
            https,
            host,
            port,
            path_and_query,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            4000,
        )
    })
    .map_err(WeatherRequestError::message)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

fn local_hhmm() -> String {
    crate::sys_perf::local_hhmm()
}

#[derive(Clone, Debug)]
struct ResolvedLocation {
    query: String,
    lat: f64,
    lon: f64,
    resolved_at: Instant,
}

#[derive(Default)]
pub struct WeatherClient {
    location: Option<ResolvedLocation>,
}

impl WeatherClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_location_cache(&mut self) {
        self.location = None;
    }

    fn resolve_location(&mut self, city_query: &str) -> Result<ResolvedLocation, String> {
        let q = city_query.trim();
        if let Some(cached) = &self.location {
            let fresh = cached.resolved_at.elapsed() < Duration::from_secs(6 * 3600);
            if cached.query.eq_ignore_ascii_case(q) && fresh {
                return Ok(cached.clone());
            }
        }
        let loc = geocode_city(q)?;
        self.location = Some(loc.clone());
        Ok(loc)
    }

    pub fn fetch(&mut self, config: &WeatherConfig) -> Result<WeatherSnapshot, String> {
        let city = config.city.trim();
        if city.is_empty() {
            return Err("请先在天气设置中选择城市".to_owned());
        }
        let (lat, lon) = if let Some(place) = &config.location {
            place.degrees()
        } else {
            let loc = self.resolve_location(city)?;
            (loc.lat, loc.lon)
        };
        if config.source == WeatherSource::WttrIn {
            let path = format!("/{lat:.4},{lon:.4}?format=j1&lang=zh-cn");
            let json = http_get_json(true, "wttr.in", 443, &path)?;
            return parse_wttr(&json, city);
        }
        let path = format!(
            "/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,relative_humidity_2m,apparent_temperature,weather_code,wind_speed_10m,is_day&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1",
            lat, lon
        );
        let json = http_get_json(true, "api.open-meteo.com", 443, &path)?;
        let current = &json["current"];
        let temp_c = current["temperature_2m"]
            .as_f64()
            .ok_or_else(|| "缺少当前温度".to_string())? as f32;
        let feels_like_c = current["apparent_temperature"]
            .as_f64()
            .map(|v| v as f32)
            .unwrap_or(temp_c);
        let humidity = current["relative_humidity_2m"]
            .as_f64()
            .map(|v| v.round().clamp(0.0, 100.0) as u8);
        let wind_kmh = current["wind_speed_10m"].as_f64().map(|v| v as f32);
        let code = current["weather_code"].as_u64().unwrap_or(0) as u16;
        let is_day = current["is_day"].as_u64().unwrap_or(1) != 0;
        let temp_max_c = json["daily"]["temperature_2m_max"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_f64())
            .map(|v| v as f32);
        let temp_min_c = json["daily"]["temperature_2m_min"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_f64())
            .map(|v| v as f32);
        let (desc, glyph) = wmo_description(code, is_day);
        Ok(WeatherSnapshot {
            city: city.to_owned(),
            temp_c,
            feels_like_c,
            temp_max_c,
            temp_min_c,
            humidity,
            wind_kmh,
            weather_code: code,
            is_day,
            condition_text: desc.to_string(),
            icon_glyph: glyph,
            updated_label: local_hhmm(),
            error: None,
        })
    }
}

fn parse_wttr(json: &serde_json::Value, city: &str) -> Result<WeatherSnapshot, String> {
    let current = &json["current_condition"][0];
    let number = |value: &serde_json::Value| value.as_str().and_then(|s| s.parse::<f32>().ok());
    let temp_c = number(&current["temp_C"]).ok_or("wttr.in 缺少当前温度")?;
    let today = &json["weather"][0];
    let code = match current["weatherCode"].as_str() {
        Some("113") => 0,
        Some("116") => 2,
        Some("143" | "248" | "260") => 45,
        Some("263" | "266") => 53,
        Some("185" | "281" | "284") => 57,
        Some("182" | "311" | "314" | "317" | "320" | "350" | "362" | "365" | "374" | "377") => 67,
        Some("179" | "227" | "230" | "323" | "326" | "329" | "332" | "335" | "338" | "368" | "371") => 73,
        Some("200" | "386" | "389" | "392" | "395") => 95,
        Some("176" | "293" | "296" | "353") => 61,
        Some("299" | "302" | "305" | "308" | "356" | "359") => 65,
        _ => 3,
    };
    // WWO uses the same code for "Sunny" by day and "Clear" at night.
    let english = current["weatherDesc"][0]["value"].as_str().unwrap_or_default();
    let is_day = !english.trim().eq_ignore_ascii_case("clear");
    let (fallback, glyph) = wmo_description(code, is_day);
    let description = current["lang_zh-cn"][0]["value"].as_str()
        .or_else(|| current["lang_zh"][0]["value"].as_str()).unwrap_or(fallback);
    Ok(WeatherSnapshot {
        city: city.to_owned(), temp_c,
        feels_like_c: number(&current["FeelsLikeC"]).unwrap_or(temp_c),
        temp_max_c: number(&today["maxtempC"]), temp_min_c: number(&today["mintempC"]),
        humidity: number(&current["humidity"]).map(|v| v.clamp(0.0, 100.0) as u8),
        wind_kmh: number(&current["windspeedKmph"]), weather_code: code, is_day,
        condition_text: description.to_owned(), icon_glyph: glyph, updated_label: local_hhmm(), error: None,
    })
}

pub fn search_cities(query: &str) -> Result<Vec<(String, WeatherLocation)>, String> {
    let path = format!("/v1/search?name={}&count=8&language=zh&format=json", percent_encode(query.trim()));
    let json = http_get_json(true, "geocoding-api.open-meteo.com", 443, &path)?;
    let mut matches = Vec::new();
    for row in json["results"].as_array().into_iter().flatten() {
        let (Some(name), Some(lat), Some(lon)) = (row["name"].as_str(), row["latitude"].as_f64(), row["longitude"].as_f64()) else { continue };
        let region = ["admin1", "country"].into_iter().filter_map(|key| row[key].as_str())
            .filter(|s| !s.is_empty() && *s != name).collect::<Vec<_>>().join(" · ");
        matches.push((name.to_owned(), WeatherLocation {
            region, latitude_e4: (lat * 10_000.0).round() as i32, longitude_e4: (lon * 10_000.0).round() as i32,
        }));
    }
    Ok(matches)
}

fn geocode_city(city: &str) -> Result<ResolvedLocation, String> {
    let (_, place) = search_cities(city)?.into_iter().next().ok_or_else(|| format!("未找到城市：{city}"))?;
    let (lat, lon) = place.degrees();
    Ok(ResolvedLocation { query: city.to_owned(), lat, lon, resolved_at: Instant::now() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_city_stops_both_providers_before_lookup() {
        let mut client = WeatherClient::new();
        for source in [WeatherSource::OpenMeteo, WeatherSource::WttrIn] {
            let config = WeatherConfig { city: "  ".into(), source, location: None };
            assert_eq!(client.fetch(&config).unwrap_err(), "请先在天气设置中选择城市");
        }
    }

    #[test]
    fn wmo_maps_clear_rain_and_snow() {
        assert_eq!(wmo_description(0, true).0, "晴");
        assert_eq!(wmo_description(0, false).0, "晴夜");
        assert_eq!(wmo_description(61, true).0, "小雨");
        assert_eq!(wmo_description(71, true).0, "小雪");
        assert_eq!(wmo_description(95, true).0, "雷阵雨");
    }

    #[test]
    fn percent_encode_handles_utf8_city() {
        assert_eq!(percent_encode("北京"), "%E5%8C%97%E4%BA%AC");
        assert_eq!(percent_encode("New York"), "New%20York");
    }
}
