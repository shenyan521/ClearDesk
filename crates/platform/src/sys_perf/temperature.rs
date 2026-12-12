//! CPU & GPU sensor readers:
//! - CPU temperature: LibreHardwareMonitor / OpenHardwareMonitor WMI (most accurate Package/Tctl
//!   when running) -> native Windows PDH `\Thermal Zone Information(*)` (zero-admin, works out of
//!   the box on Windows 10/11) -> WMI `MSAcpi_ThermalZoneTemperature` fallback.
//! - GPU telemetry: WDDM `D3DKMTQueryAdapterInfo` (`KMTQAITYPE_ADAPTERPERFDATA`) + dynamic native
//!   `nvml.dll` fallback for NVIDIA GPUs (temperature, utilization %, VRAM) with zero hard DLL
//!   dependency and zero subprocess spawning.

use crate::com::MtaGuard;
use crate::wide::{from_wide, to_wide};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Variant::{VARIANT, VariantClear, VariantToDouble, VariantToString};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_S_TIMEDOUT, WbemLocator,
};
use windows::core::{BSTR, PCWSTR, w};

fn valid_temperature(value: f32) -> Option<f32> {
    (value.is_finite() && value >= 1.0 && value <= 150.0).then_some(value)
}

#[derive(Default)]
struct CpuTemperatures {
    package: Option<f32>,
    core: Option<f32>,
}

impl CpuTemperatures {
    fn add(&mut self, identifier: &str, name: &str, value: f32) {
        let identifier = identifier.to_ascii_lowercase();
        if !["/intelcpu/", "/amdcpu/", "/cpu/"]
            .iter()
            .any(|prefix| identifier.starts_with(prefix))
        {
            return;
        }
        let Some(value) = valid_temperature(value) else {
            return;
        };
        let name = name.to_ascii_lowercase();
        if name.contains("distance") || name.contains("tjmax") {
            return;
        }
        let target = if name.contains("package") || name.contains("tctl") || name.contains("tdie") {
            &mut self.package
        } else {
            &mut self.core
        };
        *target = Some(target.map_or(value, |prev| prev.max(value)));
    }

    fn value(&self) -> Option<f32> {
        self.package.or(self.core)
    }
}

/// Converts a raw ACPI/PDH thermal zone Kelvin reading (either tenths of Kelvin when
/// `high_precision` is true, or whole Kelvin otherwise) into Celsius, filtering invalid
/// placeholder readings (such as uninitialized 0 °C / 273.15 K).
fn thermal_kelvin_to_celsius(raw: f64, high_precision: bool) -> Option<f32> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let kelvin = if high_precision { raw / 10.0 } else { raw };
    let celsius = (kelvin - 273.15) as f32;
    valid_temperature(celsius)
}

/// Picks the best CPU-representative temperature from Windows Thermal Zone samples.
/// Prefers explicit CPU/package/primary TZ0/EC thermal zones over generic chassis sensors,
/// taking the highest valid reading within the preferred tier.
fn select_thermal_zone_celsius(samples: &[(&str, f32)]) -> Option<f32> {
    let mut preferred: Option<f32> = None;
    let mut fallback: Option<f32> = None;
    for &(name, temp_c) in samples {
        let Some(temp_c) = valid_temperature(temp_c) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_cpu_zone = lower.contains("cpu")
            || lower.contains("pkg")
            || lower.contains("core")
            || lower.contains("tz0")
            || lower.contains("tctl")
            || lower.contains("tdie")
            || lower.contains("ectz");
        if is_cpu_zone {
            preferred = Some(preferred.map_or(temp_c, |prev| prev.max(temp_c)));
        } else {
            fallback = Some(fallback.map_or(temp_c, |prev| prev.max(temp_c)));
        }
    }
    preferred.or(fallback)
}

fn property<T>(
    object: &IWbemClassObject,
    name: PCWSTR,
    convert: impl FnOnce(&VARIANT) -> Option<T>,
) -> Option<T> {
    let mut value = VARIANT::default();
    // SAFETY: WMI fills a valid VARIANT, which is cleared after conversion (including Get failures).
    unsafe {
        let result = object.Get(name, 0, &mut value, None, None);
        let converted = result.ok().and_then(|()| convert(&value));
        let _ = VariantClear(&mut value);
        converted
    }
}

fn text_property(object: &IWbemClassObject, name: PCWSTR) -> Option<String> {
    property(object, name, |value| {
        let mut text = [0u16; 256];
        // SAFETY: valid VARIANT and writable, bounded UTF-16 buffer.
        unsafe { VariantToString(value, &mut text) }.ok()?;
        Some(from_wide(&text))
    })
}

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;

#[repr(C)]
struct PdhFmtCounterValueItemDoubleW {
    sz_name: *const u16,
    c_status: u32,
    _pad: u32,
    double_value: f64,
}

struct PdhThermalReader {
    query: *mut c_void,
    high_prec: *mut c_void,
    coarse: *mut c_void,
    scratch: Vec<u64>,
}

impl Drop for PdhThermalReader {
    fn drop(&mut self) {
        windows_core::link!("pdh.dll" "system" fn PdhCloseQuery(query: *mut c_void) -> u32);
        if !self.query.is_null() {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

impl PdhThermalReader {
    fn open() -> Option<Self> {
        windows_core::link!("pdh.dll" "system" fn PdhOpenQueryW(
            data_source: *const u16,
            user_data: usize,
            query: *mut *mut c_void,
        ) -> u32);
        windows_core::link!("pdh.dll" "system" fn PdhAddEnglishCounterW(
            query: *mut c_void,
            full_counter_path: *const u16,
            user_data: usize,
            counter: *mut *mut c_void,
        ) -> u32);
        windows_core::link!("pdh.dll" "system" fn PdhCloseQuery(query: *mut c_void) -> u32);

        let mut query: *mut c_void = std::ptr::null_mut();
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 || query.is_null() {
            return None;
        }
        let add = |path: &str| -> *mut c_void {
            let wide = to_wide(path);
            let mut h: *mut c_void = std::ptr::null_mut();
            if unsafe { PdhAddEnglishCounterW(query, wide.as_ptr(), 0, &mut h) } == 0 {
                h
            } else {
                std::ptr::null_mut()
            }
        };
        let high_prec = add(r"\Thermal Zone Information(*)\High Precision Temperature");
        let coarse = add(r"\Thermal Zone Information(*)\Temperature");
        if high_prec.is_null() && coarse.is_null() {
            unsafe {
                PdhCloseQuery(query);
            }
            return None;
        }
        Some(Self {
            query,
            high_prec,
            coarse,
            scratch: Vec::new(),
        })
    }

    fn read_counter(
        counter: *mut c_void,
        high_precision: bool,
        storage: &mut Vec<u64>,
    ) -> Option<f32> {
        if counter.is_null() {
            return None;
        }
        windows_core::link!("pdh.dll" "system" fn PdhGetFormattedCounterArrayW(
            counter: *mut c_void,
            format: u32,
            buffer_size: *mut u32,
            item_count: *mut u32,
            item_buffer: *mut c_void,
        ) -> u32);
        let mut buf_size = 0u32;
        let mut item_count = 0u32;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                std::ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA || buf_size == 0 || buf_size > 256 * 1024 {
            return None;
        }
        let words = (buf_size as usize).div_ceil(std::mem::size_of::<u64>());
        if storage.len() < words {
            storage.resize(words, 0);
        }
        let mut actual_size = (words * std::mem::size_of::<u64>()) as u32;
        let status2 = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut actual_size,
                &mut item_count,
                storage.as_mut_ptr().cast(),
            )
        };
        if status2 != 0 || item_count == 0 {
            return None;
        }
        let count = (item_count as usize)
            .min(actual_size as usize / std::mem::size_of::<PdhFmtCounterValueItemDoubleW>());
        let items = unsafe {
            std::slice::from_raw_parts(
                storage.as_ptr().cast::<PdhFmtCounterValueItemDoubleW>(),
                count,
            )
        };
        let mut parsed: Vec<(String, f32)> = Vec::with_capacity(count);
        for item in items {
            if item.c_status != PDH_CSTATUS_VALID_DATA && item.c_status != PDH_CSTATUS_NEW_DATA {
                continue;
            }
            let Some(celsius) = thermal_kelvin_to_celsius(item.double_value, high_precision) else {
                continue;
            };
            let name = if item.sz_name.is_null() {
                String::new()
            } else {
                unsafe { read_wide_cstr(item.sz_name, 128) }
            };
            parsed.push((name, celsius));
        }
        let refs: Vec<(&str, f32)> = parsed.iter().map(|(n, v)| (n.as_str(), *v)).collect();
        select_thermal_zone_celsius(&refs)
    }

    fn read(&mut self) -> Option<f32> {
        windows_core::link!("pdh.dll" "system" fn PdhCollectQueryData(query: *mut c_void) -> u32);
        if self.query.is_null() || unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        Self::read_counter(self.high_prec, true, &mut self.scratch)
            .or_else(|| Self::read_counter(self.coarse, false, &mut self.scratch))
    }
}

unsafe fn read_wide_cstr(ptr: *const u16, max_chars: usize) -> String {
    let mut len = 0usize;
    while len < max_chars {
        if unsafe { *ptr.add(len) } == 0 {
            break;
        }
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    from_wide(slice)
}

#[derive(Default)]
pub(super) struct CpuTemperatureReader {
    wmi_retry_after: Option<Instant>,
    acpi_retry_after: Option<Instant>,
    pdh_probed: bool,
    pdh_thermal: Option<PdhThermalReader>,
}

pub(super) enum CpuTemperature {
    Processor(f32),
    ThermalZone(f32),
}

impl CpuTemperatureReader {
    pub(super) fn read(&mut self, include_thermal_zones: bool) -> Option<CpuTemperature> {
        let now = Instant::now();
        // 1. Prefer LibreHardwareMonitor / OpenHardwareMonitor when running (exact CPU Package/Tdie).
        if !self.wmi_retry_after.is_some_and(|retry| now < retry) {
            if let Some(value) = Self::read_hwmon_providers() {
                self.wmi_retry_after = None;
                return Some(CpuTemperature::Processor(value));
            }
            // Missing providers are normal; periodically discover one started after ClearDesk.
            self.wmi_retry_after = Some(now + Duration::from_secs(60));
        }

        if !include_thermal_zones { return None; }

        // 2. Native Windows PDH Thermal Zone Information (works without elevation or third-party apps).
        if !self.pdh_probed {
            self.pdh_probed = true;
            self.pdh_thermal = PdhThermalReader::open();
        }
        if let Some(value) = self.pdh_thermal.as_mut().and_then(PdhThermalReader::read) {
            return Some(CpuTemperature::ThermalZone(value));
        }

        // 3. Fallback: WMI ROOT\WMI MSAcpi_ThermalZoneTemperature (available when elevated).
        if !self.acpi_retry_after.is_some_and(|retry| now < retry) {
            if let Some(value) = Self::read_acpi_wmi() {
                self.acpi_retry_after = None;
                return Some(CpuTemperature::ThermalZone(value));
            }
            self.acpi_retry_after = Some(now + Duration::from_secs(60));
        }
        None
    }

    fn read_hwmon_providers() -> Option<f32> {
        let _apartment = MtaGuard::init().ok()?;
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let empty = BSTR::new();
        for namespace in [r"ROOT\LibreHardwareMonitor", r"ROOT\OpenHardwareMonitor"] {
            let Ok(services) = (unsafe {
                locator.ConnectServer(
                    &BSTR::from(namespace),
                    &empty,
                    &empty,
                    &empty,
                    0,
                    &empty,
                    None,
                )
            }) else {
                continue;
            };
            if unsafe {
                CoSetProxyBlanket(
                    &services,
                    10,
                    0,
                    None,
                    RPC_C_AUTHN_LEVEL_CALL,
                    RPC_C_IMP_LEVEL_IMPERSONATE,
                    None,
                    EOAC_NONE,
                )
            }
            .is_err()
            {
                continue;
            }
            let Ok(rows) = (unsafe {
                services.ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from("SELECT Identifier, Name, Value FROM Sensor WHERE SensorType = 'Temperature'"),
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None,
                )
            }) else {
                continue;
            };
            let mut temperatures = CpuTemperatures::default();
            let deadline = Instant::now() + Duration::from_millis(200);
            while Instant::now() < deadline {
                let mut objects = [None];
                let mut returned = 0;
                let status = unsafe { rows.Next(20, &mut objects, &mut returned) };
                if status.is_err() {
                    break;
                }
                let Some(object) = objects[0].take() else {
                    if status.0 == WBEM_S_TIMEDOUT.0 {
                        continue;
                    }
                    break;
                };
                let identifier = text_property(&object, w!("Identifier"));
                let name = text_property(&object, w!("Name"));
                let value = property(&object, w!("Value"), |v| {
                    unsafe { VariantToDouble(v) }.ok().map(|v| v as f32)
                });
                if let (Some(identifier), Some(name), Some(value)) = (identifier, name, value) {
                    temperatures.add(&identifier, &name, value);
                }
            }
            if let Some(value) = temperatures.value() {
                return Some(value);
            }
        }
        None
    }

    fn read_acpi_wmi() -> Option<f32> {
        let _apartment = MtaGuard::init().ok()?;
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let empty = BSTR::new();
        let services = unsafe {
            locator.ConnectServer(
                &BSTR::from(r"ROOT\WMI"),
                &empty,
                &empty,
                &empty,
                0,
                &empty,
                None,
            )
        }
        .ok()?;
        unsafe {
            CoSetProxyBlanket(
                &services,
                10,
                0,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        }
        .ok()?;
        let rows = unsafe {
            services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT InstanceName, CurrentTemperature FROM MSAcpi_ThermalZoneTemperature"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .ok()?;
        let mut parsed: Vec<(String, f32)> = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline {
            let mut objects = [None];
            let mut returned = 0;
            let status = unsafe { rows.Next(20, &mut objects, &mut returned) };
            if status.is_err() {
                break;
            }
            let Some(object) = objects[0].take() else {
                if status.0 == WBEM_S_TIMEDOUT.0 {
                    continue;
                }
                break;
            };
            let name = text_property(&object, w!("InstanceName")).unwrap_or_default();
            let raw = property(&object, w!("CurrentTemperature"), |v| {
                unsafe { VariantToDouble(v) }.ok()
            });
            if let Some(raw) = raw
                && let Some(c) = thermal_kelvin_to_celsius(raw, true)
            {
                parsed.push((name, c));
            }
        }
        let refs: Vec<(&str, f32)> = parsed.iter().map(|(n, v)| (n.as_str(), *v)).collect();
        select_thermal_zone_celsius(&refs)
    }
}

#[repr(C)]
#[derive(Default)]
struct OpenAdapterFromLuid {
    // LUID consists of two 32-bit parts, with 4-byte alignment.
    luid: [u32; 2],
    handle: u32,
}

#[repr(C)]
struct QueryAdapterInfo {
    handle: u32,
    kind: u32,
    data: *mut c_void,
    data_size: u32,
}

// Windows SDK d3dkmthk.h: D3DKMT_ADAPTER_PERFDATA (WDDM 2.4+).
#[repr(C)]
#[derive(Default)]
struct AdapterPerfData {
    physical_adapter_index: u32,
    memory_frequency: u64,
    max_memory_frequency: u64,
    max_memory_frequency_oc: u64,
    memory_bandwidth: u64,
    pcie_bandwidth: u64,
    fan_rpm: u32,
    power: u32,
    temperature: u32,
    power_state_override: u8,
}

pub(super) fn read_gpu_temperature(luid: i64) -> Option<f32> {
    windows_core::link!("gdi32.dll" "system" fn D3DKMTOpenAdapterFromLuid(adapter: *mut OpenAdapterFromLuid) -> i32);
    windows_core::link!("gdi32.dll" "system" fn D3DKMTQueryAdapterInfo(query: *const QueryAdapterInfo) -> i32);
    windows_core::link!("gdi32.dll" "system" fn D3DKMTCloseAdapter(handle: *const u32) -> i32);
    let mut adapter = OpenAdapterFromLuid {
        luid: [luid as u32, (luid as u64 >> 32) as u32],
        handle: 0,
    };
    // SAFETY: exact SDK layouts and pointers to writable stack locals; handle closed after query.
    unsafe {
        if D3DKMTOpenAdapterFromLuid(&mut adapter) < 0 {
            return None;
        }
        let mut data = AdapterPerfData::default();
        let query = QueryAdapterInfo {
            handle: adapter.handle,
            kind: 62, // KMTQAITYPE_ADAPTERPERFDATA
            data: (&mut data as *mut AdapterPerfData).cast(),
            data_size: std::mem::size_of::<AdapterPerfData>() as u32,
        };
        let status = D3DKMTQueryAdapterInfo(&query);
        D3DKMTCloseAdapter(&adapter.handle);
        if status < 0 {
            return None;
        }
        valid_temperature(data.temperature as f32 / 10.0)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NvmlSample {
    pub(super) temp_c: Option<f32>,
    pub(super) util_percent: Option<f32>,
    pub(super) mem_used_bytes: Option<u64>,
    pub(super) mem_total_bytes: Option<u64>,
}

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type FnNvmlShutdown = unsafe extern "C" fn() -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetMem = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32;

/// Optional runtime loader for NVIDIA's `nvml.dll` (zero hard dependency).
/// Provides instant GPU temperature, core utilization %, and VRAM telemetry on NVIDIA GPUs
/// even when PDH counters are unprimed, virtual display adapters reorder DXGI LUIDs, or WDDM
/// adapter perf queries return unsupported.
pub(super) struct NvmlReader {
    module: *mut c_void,
    device: *mut c_void,
    shutdown: FnNvmlShutdown,
    get_temp: Option<FnNvmlGetTemp>,
    get_util: Option<FnNvmlGetUtil>,
    get_mem: Option<FnNvmlGetMem>,
}

impl Drop for NvmlReader {
    fn drop(&mut self) {
        windows_core::link!("kernel32.dll" "system" fn FreeLibrary(module: *mut c_void) -> i32);
        unsafe {
            let _ = (self.shutdown)();
            if !self.module.is_null() {
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

impl NvmlReader {
    pub(super) fn open(adapter_luid: Option<i64>) -> Option<Self> {
        windows_core::link!("kernel32.dll" "system" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void);
        windows_core::link!("kernel32.dll" "system" fn FreeLibrary(module: *mut c_void) -> i32);

        // SAFETY: LOAD_LIBRARY_SEARCH_SYSTEM32 restricts nvml.dll lookup to System32, and the
        // fallback only loads the fixed absolute NVIDIA NVSMI path with altered search path.
        let module = unsafe { LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .ok()
            .filter(|m| !m.is_invalid())
            .or_else(|| {
                let path = PathBuf::from(std::env::var_os("ProgramFiles")?)
                    .join(r"NVIDIA Corporation\NVSMI\nvml.dll");
                if !path.is_absolute() {
                    return None;
                }
                let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                // SAFETY: `wide` is a null-terminated UTF-16 absolute path.
                unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH) }
                    .ok()
                    .filter(|m| !m.is_invalid())
            })?
            .0;
        if module.is_null() {
            return None;
        }
        let sym = |name: &[u8]| -> *mut c_void { unsafe { GetProcAddress(module, name.as_ptr()) } };
        let init_p = sym(b"nvmlInit_v2\0");
        let shutdown_p = sym(b"nvmlShutdown\0");
        let count_p = sym(b"nvmlDeviceGetCount_v2\0");
        let handle_p = sym(b"nvmlDeviceGetHandleByIndex_v2\0");
        if init_p.is_null() || shutdown_p.is_null() || count_p.is_null() || handle_p.is_null() {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return None;
        }
        let init: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(init_p) };
        let shutdown: FnNvmlShutdown = unsafe { std::mem::transmute(shutdown_p) };
        let get_count: unsafe extern "C" fn(*mut u32) -> i32 =
            unsafe { std::mem::transmute(count_p) };
        let get_handle: unsafe extern "C" fn(u32, *mut *mut c_void) -> i32 =
            unsafe { std::mem::transmute(handle_p) };
        let temp_p = sym(b"nvmlDeviceGetTemperature\0");
        let util_p = sym(b"nvmlDeviceGetUtilizationRates\0");
        let mem_p = sym(b"nvmlDeviceGetMemoryInfo\0");
        let luid_p = sym(b"nvmlDeviceGetLuid\0");
        type GetLuid = unsafe extern "C" fn(*mut c_void, *mut u8, *mut u32) -> i32;
        let get_luid: Option<GetLuid> = (!luid_p.is_null()).then(|| unsafe { std::mem::transmute(luid_p) });
        let get_temp: Option<FnNvmlGetTemp> =
            (!temp_p.is_null()).then(|| unsafe { std::mem::transmute(temp_p) });
        let get_util: Option<FnNvmlGetUtil> =
            (!util_p.is_null()).then(|| unsafe { std::mem::transmute(util_p) });
        let get_mem: Option<FnNvmlGetMem> =
            (!mem_p.is_null()).then(|| unsafe { std::mem::transmute(mem_p) });

        if unsafe { init() } != 0 {
            unsafe {
                let _ = FreeLibrary(module);
            }
            return None;
        }
        let mut count = 0u32;
        if unsafe { get_count(&mut count) } != 0 || count == 0 {
            unsafe {
                let _ = shutdown();
                let _ = FreeLibrary(module);
            }
            return None;
        }
        let mut matched_device: *mut c_void = std::ptr::null_mut();
        let mut best_device: *mut c_void = std::ptr::null_mut();
        let mut best_vram: u64 = 0;
        for idx in 0..count.min(8) {
            let mut dev: *mut c_void = std::ptr::null_mut();
            if unsafe { get_handle(idx, &mut dev) } != 0 || dev.is_null() {
                continue;
            }
            if let Some(wanted) = adapter_luid {
                let mut bytes = [0u8; 8];
                let mut mask = 0;
                if get_luid.is_some_and(|read| unsafe { read(dev, bytes.as_mut_ptr(), &mut mask) == 0 })
                    && i64::from_le_bytes(bytes) == wanted
                {
                    matched_device = dev;
                    break;
                }
            }
            let total = get_mem
                .and_then(|f| {
                    let mut m = NvmlMemory::default();
                    (unsafe { f(dev, &mut m) } == 0).then_some(m.total)
                })
                .unwrap_or(0);
            if best_device.is_null() || total > best_vram {
                best_device = dev;
                best_vram = total;
            }
        }
        // Prefer exact DXGI LUID match, but fall back to the highest-VRAM NVIDIA GPU when
        // virtual display adapters clone or reorder DXGI adapter LUIDs.
        let chosen = if !matched_device.is_null() { matched_device } else { best_device };
        if chosen.is_null() {
            unsafe {
                let _ = shutdown();
                let _ = FreeLibrary(module);
            }
            return None;
        }
        Some(Self {
            module,
            device: chosen,
            shutdown,
            get_temp,
            get_util,
            get_mem,
        })
    }

    pub(super) fn read(&self) -> NvmlSample {
        let mut out = NvmlSample::default();
        if let Some(f) = self.get_temp {
            let mut temp = 0u32;
            // NVML_TEMPERATURE_GPU = 0
            if unsafe { f(self.device, 0, &mut temp) } == 0 {
                out.temp_c = valid_temperature(temp as f32);
            }
        }
        if let Some(f) = self.get_util {
            let mut util = NvmlUtilization::default();
            if unsafe { f(self.device, &mut util) } == 0 {
                out.util_percent = Some((util.gpu as f32).clamp(0.0, 100.0));
            }
        }
        if let Some(f) = self.get_mem {
            let mut mem = NvmlMemory::default();
            if unsafe { f(self.device, &mut mem) } == 0 && mem.total > 0 {
                out.mem_used_bytes = Some(mem.used);
                out.mem_total_bytes = Some(mem.total);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_temperature_prefers_package_and_excludes_other_hardware() {
        let mut sensors = CpuTemperatures::default();
        sensors.add("/intelcpu/0/temperature/1", "CPU Core #1", 68.0);
        sensors.add("/intelcpu/0/temperature/0", "CPU Package", 61.0);
        sensors.add("/nvidiagpu/0/temperature/0", "GPU Core", 90.0);
        sensors.add("/lpc/0/temperature/0", "CPU", 95.0);
        sensors.add("/intelcpu/0/temperature/2", "CPU Package", f32::NAN);
        sensors.add("/intelcpu/0/temperature/3", "CPU Package", 0.0);
        assert_eq!(sensors.value(), Some(61.0));
    }

    #[test]
    fn cpu_temperature_uses_hottest_core_or_amd_control_reading() {
        let mut sensors = CpuTemperatures::default();
        sensors.add("/amdcpu/0/temperature/1", "Core #1", 65.0);
        sensors.add("/amdcpu/0/temperature/2", "Core #2", 67.0);
        sensors.add("/amdcpu/0/temperature/3", "Distance to TjMax", 99.0);
        sensors.add("/amdcpu/0/temperature/4", "Core #4", -1.0);
        sensors.add("/amdcpu/0/temperature/5", "Core #5", 255.0);
        assert_eq!(sensors.value(), Some(67.0));
        sensors.add("/amdcpu/0/temperature/0", "Core (Tctl/Tdie)", 64.0);
        assert_eq!(sensors.value(), Some(64.0));
        assert_eq!(CpuTemperatures::default().value(), None);
    }

    #[test]
    fn thermal_zone_kelvin_conversion_and_selection() {
        let c = thermal_kelvin_to_celsius(3272.0, true).unwrap();
        assert!((c - 54.05).abs() < 0.05);
        let c2 = thermal_kelvin_to_celsius(327.0, false).unwrap();
        assert!((c2 - 53.85).abs() < 0.05);
        assert_eq!(thermal_kelvin_to_celsius(2732.0, true), None);
        assert_eq!(thermal_kelvin_to_celsius(0.0, true), None);
        assert_eq!(
            select_thermal_zone_celsius(&[
                (r"\_SB.CHASSIS", 42.0),
                (r"\_TZ.TZ00", 54.0),
                (r"\_SB.ECTZ", 52.0),
            ]),
            Some(54.0)
        );
        assert_eq!(
            select_thermal_zone_celsius(&[(r"\_SB.BOARD", 41.0)]),
            Some(41.0)
        );
    }

    #[test]
    fn gpu_ffi_layout_matches_windows_sdk() {
        assert_eq!(std::mem::size_of::<OpenAdapterFromLuid>(), 12);
        assert_eq!(std::mem::size_of::<AdapterPerfData>(), 64);
        assert_eq!(std::mem::offset_of!(AdapterPerfData, temperature), 56);
    }
}
