//! Lightweight system performance telemetry: CPU %, RAM, network, GPU VRAM and temperatures.
//! Uses native Win32/DXGI/WDDM APIs; CPU temperature optionally reads an existing hardware-monitor
//! WMI provider on the telemetry worker. No sensor driver or subprocess is installed or launched.

mod temperature;

use temperature::{CpuTemperatureReader, NvmlReader, NvmlSample, read_gpu_temperature};

use crate::wide::{from_wide, to_wide};
use std::collections::HashMap;
use std::ffi::c_void;
use std::time::Instant;
use windows_core::{GUID, HRESULT, Interface};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerfSensors {
    pub cpu_temperature: bool,
    pub graphics: bool,
    pub network: bool,
}

impl PerfSensors {
    pub const ALL: Self = Self { cpu_temperature: true, graphics: true, network: true };
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerfSnapshot {
    pub cpu_percent: f32,
    pub cpu_delta: f32,
    pub cpu_temp_c: Option<f32>,
    pub thermal_zone_temp_c: Option<f32>,
    pub mem_percent: f32,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
    pub mem_delta_mb: i32,
    pub gpu_vram_used_gb: Option<f32>,
    pub gpu_vram_total_gb: Option<f32>,
    pub gpu_vram_percent: Option<f32>,
    pub gpu_vram_used_mb: Option<u32>,
    pub gpu_vram_delta_mb: Option<i32>,
    pub gpu_shared_used_gb: Option<f32>,
    pub gpu_util_percent: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub net_down_bps: u64,
    pub net_up_bps: u64,
    pub cpu_history: Vec<u8>,
    pub mem_history: Vec<u8>,
    pub gpu_history: Vec<u8>,
    pub vram_history_mb: Vec<u32>,
    pub sample_seq: u64,
    pub updated_hms: String,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FILETIME {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

impl FILETIME {
    fn to_u64(self) -> u64 {
        (u64::from(self.dw_high_date_time) << 32) | u64::from(self.dw_low_date_time)
    }
}

#[repr(C)]
struct MEMORYSTATUSEX {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

/// Subset of `MIB_IF_ROW2` layout (Windows Vista+ x64, 1352 bytes).
/// Instead of hardcoding fragile huge structs, we use `GetIfTable` (IPv4 32-bit counters) or
/// exact verified `MIB_IF_ROW2` offsets. Even simpler & 100% ABI-stable: `GetIfTable2` with
/// exact documented offsets verified against Windows SDK `netioapi.h` (`MIB_IF_ROW2`).
/// Let's use `GetIfTable` (`MIB_IFROW`, documented fixed 860-byte ABI) OR `GetIfTable2`?
/// Wait: `MIB_IF_ROW2` is 64-bit counters (no 4 GiB wrap on gigabit links!). Let's match exact
/// `netioapi.h` x64 layout, AND double-check its size (1352 bytes) in a compile-time assert.
const IF_MAX_STRING_SIZE: usize = 256;
const IF_MAX_PHYS_ADDRESS_LENGTH: usize = 32;
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_OPER_STATUS_UP: u32 = 1;

#[repr(C)]
struct MIB_IF_ROW2 {
    interface_luid: u64,
    interface_index: u32,
    interface_guid: GUID,
    alias: [u16; IF_MAX_STRING_SIZE + 1],
    description: [u16; IF_MAX_STRING_SIZE + 1],
    physical_address_length: u32,
    physical_address: [u8; IF_MAX_PHYS_ADDRESS_LENGTH],
    permanent_physical_address: [u8; IF_MAX_PHYS_ADDRESS_LENGTH],
    mtu: u32,
    if_type: u32,
    tunnel_type: u32,
    media_type: u32,
    physical_medium_type: u32,
    access_type: u32,
    direction_type: u32,
    interface_and_oper_status_flags: u8,
    oper_status: u32,
    admin_status: u32,
    media_connect_state: u32,
    network_guid: GUID,
    connection_type: u32,
    transmit_link_speed: u64,
    receive_link_speed: u64,
    in_octets: u64,
    in_ucast_pkts: u64,
    in_nucast_pkts: u64,
    in_discards: u64,
    in_errors: u64,
    in_unknown_protos: u64,
    in_ucast_octets: u64,
    in_multicast_octets: u64,
    in_broadcast_octets: u64,
    out_octets: u64,
    out_ucast_pkts: u64,
    out_nucast_pkts: u64,
    out_discards: u64,
    out_errors: u64,
    out_ucast_octets: u64,
    out_multicast_octets: u64,
    out_broadcast_octets: u64,
    out_qlen: u64,
}

#[repr(C)]
struct MIB_IF_TABLE2 {
    num_entries: u32,
    _pad: u32,
    table: [MIB_IF_ROW2; 1],
}

// Verify x64 struct size matches Windows SDK `sizeof(MIB_IF_ROW2) == 1352`.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<MIB_IF_ROW2>() == 1352);

mod dxgi_raw {
    use core::ffi::c_void;
    use windows_core::HRESULT;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DXGI_QUERY_VIDEO_MEMORY_INFO {
        pub budget: u64,
        pub current_usage: u64,
        pub available_for_reservation: u64,
        pub current_reservation: u64,
    }

    #[repr(C)]
    pub struct DXGI_ADAPTER_DESC1 {
        pub description: [u16; 128],
        pub vendor_id: u32,
        pub device_id: u32,
        pub sub_sys_id: u32,
        pub revision: u32,
        pub dedicated_video_memory: usize,
        pub dedicated_system_memory: usize,
        pub shared_system_memory: usize,
        pub adapter_luid: i64,
        pub flags: u32,
    }

    windows_core::imp::define_interface!(
        IDXGIFactory1,
        IDXGIFactory1_Vtbl,
        0x770aae78_f26f_4dba_a829_253c83d1b387
    );
    windows_core::imp::interface_hierarchy!(IDXGIFactory1, windows_core::IUnknown);
    #[repr(C)]
    pub struct IDXGIFactory1_Vtbl {
        pub base__: windows_core::IUnknown_Vtbl,
        pub set_private_data: usize,
        pub set_private_data_interface: usize,
        pub get_private_data: usize,
        pub get_parent: usize,
        pub enum_adapters: usize,
        pub make_window_association: usize,
        pub get_window_association: usize,
        pub create_swap_chain: usize,
        pub create_software_adapter: usize,
        pub enum_adapters1:
            unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
        pub is_current: usize,
    }

    windows_core::imp::define_interface!(
        IDXGIAdapter1,
        IDXGIAdapter1_Vtbl,
        0x29038f61_3839_4626_91fd_086879011a05
    );
    windows_core::imp::interface_hierarchy!(IDXGIAdapter1, windows_core::IUnknown);
    #[repr(C)]
    pub struct IDXGIAdapter1_Vtbl {
        pub base__: windows_core::IUnknown_Vtbl,
        pub set_private_data: usize,
        pub set_private_data_interface: usize,
        pub get_private_data: usize,
        pub get_parent: usize,
        pub enum_outputs: usize,
        pub get_desc: usize,
        pub check_interface_support: usize,
        pub get_desc1: unsafe extern "system" fn(*mut c_void, *mut DXGI_ADAPTER_DESC1) -> HRESULT,
    }

    windows_core::imp::define_interface!(
        IDXGIAdapter3,
        IDXGIAdapter3_Vtbl,
        0x645967a4_1392_4310_a798_8053ce3e93fd
    );
    windows_core::imp::interface_hierarchy!(IDXGIAdapter3, windows_core::IUnknown);
    #[repr(C)]
    pub struct IDXGIAdapter3_Vtbl {
        pub base__: windows_core::IUnknown_Vtbl,
        // IDXGIObject (4)
        pub set_private_data: usize,
        pub set_private_data_interface: usize,
        pub get_private_data: usize,
        pub get_parent: usize,
        // IDXGIAdapter (3)
        pub enum_outputs: usize,
        pub get_desc: usize,
        pub check_interface_support: usize,
        // IDXGIAdapter1 (1)
        pub get_desc1: usize,
        // IDXGIAdapter2 (1)
        pub get_desc2: usize,
        // IDXGIAdapter3
        pub register_hardware_content_protection_teardown_status_event: usize,
        pub unregister_hardware_content_protection_teardown_status: usize,
        pub query_video_memory_info: unsafe extern "system" fn(
            *mut c_void,
            u32,
            u32,
            *mut DXGI_QUERY_VIDEO_MEMORY_INFO,
        ) -> HRESULT,
    }
}

use dxgi_raw::*;

/// Pure CPU percentage math from two consecutive `GetSystemTimes` samples.
pub fn cpu_percent_delta(
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    idle: u64,
    kernel: u64,
    user: u64,
) -> f32 {
    let d_idle = idle.saturating_sub(prev_idle);
    let d_kernel = kernel.saturating_sub(prev_kernel);
    let d_user = user.saturating_sub(prev_user);
    // Windows `kernel` time includes `idle` time.
    let total = d_kernel.saturating_add(d_user);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(d_idle);
    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    windows_core::link!("kernel32.dll" "system" fn GetSystemTimes(
        idle: *mut FILETIME,
        kernel: *mut FILETIME,
        user: *mut FILETIME,
    ) -> i32);
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: out-pointers to valid stack locals.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    (ok != 0).then(|| (idle.to_u64(), kernel.to_u64(), user.to_u64()))
}

fn read_memory() -> (f32, f32, f32) {
    windows_core::link!("kernel32.dll" "system" fn GlobalMemoryStatusEx(buf: *mut MEMORYSTATUSEX) -> i32);
    let mut ms = MEMORYSTATUSEX {
        dw_length: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `dw_length` initialized to exact struct size.
    if unsafe { GlobalMemoryStatusEx(&mut ms) } == 0 || ms.ull_total_phys == 0 {
        return (0.0, 0.0, 0.0);
    }
    let used = ms.ull_total_phys.saturating_sub(ms.ull_avail_phys);
    let gb = (1u64 << 30) as f64;
    let total_gb = (ms.ull_total_phys as f64 / gb) as f32;
    let used_gb = (used as f64 / gb) as f32;
    let pct = ((used as f64 / ms.ull_total_phys as f64) * 100.0).clamp(0.0, 100.0) as f32;
    (pct, used_gb, total_gb)
}

fn read_net_totals() -> Option<(u64, u64)> {
    windows_core::link!("iphlpapi.dll" "system" fn GetIfTable2(table: *mut *mut MIB_IF_TABLE2) -> u32);
    windows_core::link!("iphlpapi.dll" "system" fn FreeMibTable(memory: *mut c_void));

    let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: Windows allocates the table and we free it with `FreeMibTable`.
    let status = unsafe { GetIfTable2(&mut table_ptr) };
    if status != 0 || table_ptr.is_null() {
        return None;
    }
    let mut rx: u64 = 0;
    let mut tx: u64 = 0;
    // SAFETY: `num_entries` rows start at `(*table_ptr).table`.
    unsafe {
        let count = (*table_ptr).num_entries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).table.as_ptr(), count);
        for row in rows {
            if row.oper_status != IF_OPER_STATUS_UP {
                continue;
            }
            if row.if_type == IF_TYPE_SOFTWARE_LOOPBACK || row.if_type == IF_TYPE_TUNNEL {
                continue;
            }
            // Bit 0 = HardwareInterface, Bit 1 = FilterInterface; exclude NDIS filter drivers
            // (WFP / QoS / AV filters) to avoid double-counting traffic.
            if (row.interface_and_oper_status_flags & 0x01) == 0
                || (row.interface_and_oper_status_flags & 0x02) != 0
            {
                continue;
            }
            // MediaConnectStateConnected == 1
            if row.media_connect_state != 1 {
                continue;
            }
            rx = rx.saturating_add(row.in_octets);
            tx = tx.saturating_add(row.out_octets);
        }
        FreeMibTable(table_ptr.cast());
    }
    Some((rx, tx))
}

/// Formats a DXGI adapter LUID (`i64` holding LowPart in bits 0..32 and HighPart in bits 32..64)
/// into the Windows PDH `\GPU Adapter Memory(*)\Dedicated Usage` instance name prefix.
pub fn gpu_luid_pdh_prefix(adapter_luid: i64) -> String {
    let raw = adapter_luid as u64;
    let low = raw as u32;
    let high = (raw >> 32) as u32;
    format!("luid_0x{high:08x}_0x{low:08x}_phys_")
}

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_LARGE: u32 = 0x0000_0400;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;

#[repr(C)]
struct PdhFmtCounterValueItemLargeW {
    sz_name: *const u16,
    c_status: u32,
    _pad: u32,
    large_value: i64,
}

#[repr(C)]
struct PdhFmtCounterValueItemDoubleW {
    sz_name: *const u16,
    c_status: u32,
    _pad: u32,
    double_value: f64,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PdhFmtCounterValueItemLargeW>() == 24);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PdhFmtCounterValueItemDoubleW>() == 24);

/// Extracts the per-engine grouping key (e.g. `phys_0_eng_0_engtype_3d`) from a Windows
/// `\GPU Engine(*)\Utilization Percentage` instance name matching `luid_prefix`.
pub fn gpu_engine_group_key<'a>(instance: &'a str, luid_prefix: &str) -> Option<&'a str> {
    let idx = instance.find(luid_prefix)?;
    let tail = &instance[idx + luid_prefix.len()..];
    // `tail` starts at `<phys_idx>_eng_<n>_engtype_<kind>` (e.g. `0_eng_0_engtype_3d`).
    if tail.contains("_eng_") {
        Some(tail)
    } else {
        None
    }
}

struct PdhGpuCounters {
    query: *mut c_void,
    dedicated: *mut c_void,
    shared: *mut c_void,
    engine: *mut c_void,
    engine_primed: bool,
    scratch: Vec<u64>,
}

impl Drop for PdhGpuCounters {
    fn drop(&mut self) {
        windows_core::link!("pdh.dll" "system" fn PdhCloseQuery(query: *mut c_void) -> u32);
        if !self.query.is_null() {
            // SAFETY: valid PDH query handle owned by this struct.
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct GpuPdhSample {
    dedicated_bytes: Option<u64>,
    shared_bytes: Option<u64>,
    util_percent: Option<f32>,
}

impl PdhGpuCounters {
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
        let dedicated = add(r"\GPU Adapter Memory(*)\Dedicated Usage");
        let shared = add(r"\GPU Adapter Memory(*)\Shared Usage");
        let engine = add(r"\GPU Engine(*)\Utilization Percentage");
        if dedicated.is_null() && shared.is_null() && engine.is_null() {
            unsafe {
                PdhCloseQuery(query);
            }
            return None;
        }
        let mut this = Self {
            query,
            dedicated,
            shared,
            engine,
            engine_primed: false,
            scratch: Vec::new(),
        };
        this.prime();
        Some(this)
    }

    /// Collects one baseline sample so rate counters (`\GPU Engine(*)\Utilization Percentage`)
    /// have a fresh baseline after startup or pause resume.
    fn prime(&mut self) {
        windows_core::link!("pdh.dll" "system" fn PdhCollectQueryData(query: *mut c_void) -> u32);
        if !self.query.is_null() && unsafe { PdhCollectQueryData(self.query) } == 0 {
            self.engine_primed = true;
        }
    }

    fn read_counter_array<T, R>(
        counter: *mut c_void,
        format: u32,
        max_bytes: u32,
        storage: &mut Vec<u64>,
        parse: impl FnOnce(&[T]) -> Option<R>,
    ) -> Option<R> {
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
                format,
                &mut buf_size,
                &mut item_count,
                std::ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA || buf_size == 0 || buf_size > max_bytes {
            return None;
        }
        // Retry once if new GPU processes enlarged the array between the size probe and read.
        let mut actual_size = 0u32;
        let mut ok = false;
        for _ in 0..2 {
            if buf_size == 0 || buf_size > max_bytes {
                return None;
            }
            let words = (buf_size as usize).div_ceil(std::mem::size_of::<u64>());
            if storage.len() < words {
                storage.resize(words, 0);
            }
            actual_size = (words * std::mem::size_of::<u64>()) as u32;
            let status2 = unsafe {
                PdhGetFormattedCounterArrayW(
                    counter,
                    format,
                    &mut actual_size,
                    &mut item_count,
                    storage.as_mut_ptr().cast(),
                )
            };
            if status2 == 0 {
                ok = item_count > 0;
                break;
            }
            if status2 != PDH_MORE_DATA {
                return None;
            }
            buf_size = actual_size;
        }
        if !ok {
            return None;
        }
        let count = (item_count as usize).min(actual_size as usize / std::mem::size_of::<T>());
        // SAFETY: `storage` is 8-byte aligned and sized for at least `count` `T` items.
        let items = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<T>(), count) };
        parse(items)
    }

    fn read_memory_counter(
        counter: *mut c_void,
        luid_prefix: Option<&str>,
        storage: &mut Vec<u64>,
    ) -> Option<u64> {
        Self::read_counter_array::<PdhFmtCounterValueItemLargeW, u64>(
            counter,
            PDH_FMT_LARGE,
            1024 * 1024,
            storage,
            |items| {
                let mut matched_sum: Option<u64> = None;
                let mut fallback_max: Option<u64> = None;
                for item in items {
                    if (item.c_status != PDH_CSTATUS_VALID_DATA
                        && item.c_status != PDH_CSTATUS_NEW_DATA)
                        || item.large_value < 0
                    {
                        continue;
                    }
                    let bytes = item.large_value as u64;
                    fallback_max = Some(fallback_max.map_or(bytes, |m| m.max(bytes)));
                    if let Some(prefix) = luid_prefix
                        && !item.sz_name.is_null()
                    {
                        let name = unsafe { read_wide_cstr(item.sz_name, 256) }.to_ascii_lowercase();
                        if name.starts_with(prefix) {
                            matched_sum = Some(matched_sum.unwrap_or(0).saturating_add(bytes));
                        }
                    }
                }
                if luid_prefix.is_some() { matched_sum.or(fallback_max) } else { fallback_max }
            },
        )
    }

    /// Reads Task-Manager-style overall GPU utilization % for `luid_prefix` by summing each
    /// engine's per-process utilization and taking the peak engine utilization (`0..=100%`).
    /// Without a DXGI selection, group by adapter and engine across processes.
    fn read_engine_util(
        counter: *mut c_void,
        luid_prefix: Option<&str>,
        storage: &mut Vec<u64>,
    ) -> Option<f32> {
        Self::read_counter_array::<PdhFmtCounterValueItemDoubleW, f32>(
            counter,
            PDH_FMT_DOUBLE,
            2 * 1024 * 1024,
            storage,
            |items| {
                let mut per_engine: HashMap<String, f64> = HashMap::new();
                let mut all_engines: HashMap<String, f64> = HashMap::new();
                for item in items {
                    if (item.c_status != PDH_CSTATUS_VALID_DATA
                        && item.c_status != PDH_CSTATUS_NEW_DATA)
                        || !item.double_value.is_finite()
                        || item.double_value < 0.0
                        || item.sz_name.is_null()
                    {
                        continue;
                    }
                    let name = unsafe { read_wide_cstr(item.sz_name, 256) }.to_ascii_lowercase();
                    if let Some(prefix) = luid_prefix {
                        if let Some(key) = gpu_engine_group_key(&name, prefix) {
                            *per_engine.entry(key.to_string()).or_default() += item.double_value;
                        }
                    }
                    if let Some(i) = name.find("luid_") {
                        *all_engines.entry(name[i..].to_string()).or_default() += item.double_value;
                    }
                }
                let chosen = if luid_prefix.is_some() && !per_engine.is_empty() {
                    &per_engine
                } else {
                    &all_engines
                };
                let peak = chosen.values().copied().reduce(f64::max)?;
                Some(peak.clamp(0.0, 100.0) as f32)
            },
        )
    }

    fn collect(&mut self, luid_prefix: Option<&str>) -> GpuPdhSample {
        windows_core::link!("pdh.dll" "system" fn PdhCollectQueryData(query: *mut c_void) -> u32);
        if self.query.is_null() || unsafe { PdhCollectQueryData(self.query) } != 0 {
            return GpuPdhSample::default();
        }
        let dedicated_bytes =
            Self::read_memory_counter(self.dedicated, luid_prefix, &mut self.scratch);
        let shared_bytes = Self::read_memory_counter(self.shared, luid_prefix, &mut self.scratch);
        let util_percent = if self.engine_primed {
            Self::read_engine_util(self.engine, luid_prefix, &mut self.scratch)
        } else {
            self.engine_primed = true;
            None
        };
        GpuPdhSample {
            dedicated_bytes,
            shared_bytes,
            util_percent,
        }
    }
}

unsafe fn read_wide_cstr(ptr: *const u16, max_chars: usize) -> String {
    let mut len = 0usize;
    while len < max_chars {
        // SAFETY: caller passes a NUL-terminated wide string pointer from PDH.
        if unsafe { *ptr.add(len) } == 0 {
            break;
        }
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    from_wide(slice)
}

pub fn local_hms() -> String {
    let mut st = crate::bindings::SYSTEMTIME::default();
    // SAFETY: plain out-struct filled by kernel32.
    unsafe {
        windows_core::link!("kernel32.dll" "system" fn GetLocalTime(st: *mut crate::bindings::SYSTEMTIME));
        GetLocalTime(&mut st);
    }
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}

pub fn local_hhmm() -> String {
    let mut st = crate::bindings::SYSTEMTIME::default();
    // SAFETY: plain out-struct filled by kernel32.
    unsafe {
        windows_core::link!("kernel32.dll" "system" fn GetLocalTime(st: *mut crate::bindings::SYSTEMTIME));
        GetLocalTime(&mut st);
    }
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

fn pick_primary_gpu_adapter() -> Option<(IDXGIAdapter3, u64, String, i64)> {
    windows_core::link!("dxgi.dll" "system" fn CreateDXGIFactory1(
        riid: *const GUID,
        factory: *mut *mut c_void,
    ) -> HRESULT);

    let mut raw_factory: *mut c_void = std::ptr::null_mut();
    // SAFETY: COM factory creation with matching IID.
    let hr = unsafe { CreateDXGIFactory1(&IDXGIFactory1::IID, &mut raw_factory) };
    if hr.is_err() || raw_factory.is_null() {
        return None;
    }
    // SAFETY: `raw_factory` is a valid non-null `IDXGIFactory1` with 1 refcount.
    let factory = unsafe { IDXGIFactory1::from_raw(raw_factory) };
    let mut best: Option<(IDXGIAdapter3, u64, String, i64)> = None;
    for idx in 0..16u32 {
        let mut raw_adapter: *mut c_void = std::ptr::null_mut();
        // SAFETY: vtable call on valid factory.
        let hr = unsafe { (factory.vtable().enum_adapters1)(factory.as_raw(), idx, &mut raw_adapter) };
        if hr.is_err() || raw_adapter.is_null() {
            break;
        }
        // SAFETY: `raw_adapter` is a valid `IDXGIAdapter1`.
        let adapter1 = unsafe { IDXGIAdapter1::from_raw(raw_adapter) };
        let mut desc: DXGI_ADAPTER_DESC1 = unsafe { std::mem::zeroed() };
        if unsafe { (adapter1.vtable().get_desc1)(adapter1.as_raw(), &mut desc) }.is_err() {
            continue;
        }
        // Skip software WARP adapter (DXGI_ADAPTER_FLAG_SOFTWARE == 2).
        if (desc.flags & 2) != 0 {
            continue;
        }
        let vram = desc.dedicated_video_memory as u64;
        let luid_prefix = gpu_luid_pdh_prefix(desc.adapter_luid);
        if let Ok(adapter3) = adapter1.cast::<IDXGIAdapter3>() {
            let better = best.as_ref().is_none_or(|(_, best_vram, _, _)| vram > *best_vram);
            if better {
                best = Some((adapter3, vram, luid_prefix, desc.adapter_luid));
            }
        }
    }
    best
}

pub struct PerfSampler {
    prev_cpu: Option<(u64, u64, u64)>,
    prev_net: Option<(u64, u64, Instant)>,
    prev_cpu_pct: Option<f32>,
    prev_mem_mb: Option<i64>,
    prev_vram_mb: Option<i64>,
    gpu_adapter: Option<(IDXGIAdapter3, u64, String, i64)>,
    cpu_temperature: CpuTemperatureReader,
    gpu_pdh: Option<PdhGpuCounters>,
    gpu_nvml: Option<NvmlReader>,
    gpu_probed: bool,
    cpu_history: Vec<u8>,
    mem_history: Vec<u8>,
    gpu_history: Vec<u8>,
    vram_history_mb: Vec<u32>,
    sample_seq: u64,
}

impl Default for PerfSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfSampler {
    pub fn new() -> Self {
        Self {
            prev_cpu: read_system_times(),
            prev_net: read_net_totals().map(|(rx, tx)| (rx, tx, Instant::now())),
            prev_cpu_pct: None,
            prev_mem_mb: None,
            prev_vram_mb: None,
            gpu_adapter: None,
            cpu_temperature: CpuTemperatureReader::default(),
            gpu_pdh: None,
            gpu_nvml: None,
            gpu_probed: false,
            cpu_history: Vec::with_capacity(20),
            mem_history: Vec::with_capacity(20),
            gpu_history: Vec::with_capacity(20),
            vram_history_mb: Vec::with_capacity(20),
            sample_seq: 0,
        }
    }

    fn ensure_gpu_ready(&mut self) {
        if !self.gpu_probed {
            self.gpu_probed = true;
            self.gpu_adapter = pick_primary_gpu_adapter();
            self.gpu_pdh = PdhGpuCounters::open();
            self.gpu_nvml = NvmlReader::open(self.gpu_adapter.as_ref().map(|adapter| adapter.3));
        }
    }

    /// Releases PDH GPU query handles and DXGI adapter references while performance sampling
    /// is paused or unused, reclaiming PDH heap/kernel buffers.
    pub fn pause(&mut self) {
        self.set_graphics_enabled(false);
        self.prev_net = None;
        self.cpu_temperature = CpuTemperatureReader::default();
    }

    pub fn set_graphics_enabled(&mut self, enabled: bool) {
        if enabled {
            self.ensure_gpu_ready();
        } else if self.gpu_probed {
            self.gpu_pdh = None;
            self.gpu_nvml = None;
            self.gpu_adapter = None;
            self.gpu_probed = false;
            self.prev_vram_mb = None;
        }
    }

    /// Resets differential baselines after a pause so the first resumed reading doesn't average
    /// across hours of paused time.
    pub fn reset_baselines(&mut self) {
        self.prime(PerfSensors::ALL);
    }

    pub fn prime(&mut self, needs: PerfSensors) {
        self.prev_cpu = read_system_times();
        self.prev_net = if needs.network { read_net_totals().map(|(rx, tx)| (rx, tx, Instant::now())) } else { None };
        self.set_graphics_enabled(needs.graphics);
        if let Some(pdh) = self.gpu_pdh.as_mut() {
            pdh.prime();
        }
    }

    pub fn sample_network(&mut self) -> Option<(u64, u64)> {
        let (rx, tx) = read_net_totals()?;
        let now = Instant::now();
        let (prev_rx, prev_tx, at) = self.prev_net.replace((rx, tx, now))?;
        let secs = now.duration_since(at).as_secs_f64();
        (secs >= 0.15).then(|| (
            (rx.saturating_sub(prev_rx) as f64 / secs) as u64,
            (tx.saturating_sub(prev_tx) as f64 / secs) as u64,
        ))
    }

    pub fn sample(&mut self) -> PerfSnapshot {
        self.sample_with(PerfSensors::ALL, true)
    }

    pub fn sample_for_widgets(&mut self, needs: PerfSensors) -> PerfSnapshot {
        self.sample_with(needs, true)
    }

    fn sample_with(&mut self, needs: PerfSensors, include_thermal_zones: bool) -> PerfSnapshot {
        let cpu_percent = match read_system_times() {
            Some((idle, kernel, user)) => {
                let pct = self
                    .prev_cpu
                    .map(|(pi, pk, pu)| cpu_percent_delta(pi, pk, pu, idle, kernel, user))
                    .unwrap_or(0.0);
                self.prev_cpu = Some((idle, kernel, user));
                pct
            }
            None => 0.0,
        };
        let cpu_delta = self.prev_cpu_pct.map_or(0.0, |prev| cpu_percent - prev);
        self.prev_cpu_pct = Some(cpu_percent);

        let (mem_percent, mem_used_gb, mem_total_gb) = read_memory();
        let mem_mb = (mem_used_gb as f64 * 1024.0).round() as i64;
        let mem_delta_mb = self
            .prev_mem_mb
            .map_or(0, |prev| (mem_mb - prev).clamp(i32::MIN as i64, i32::MAX as i64) as i32);
        self.prev_mem_mb = Some(mem_mb);

        let (net_down_bps, net_up_bps) = if needs.network {
            self.sample_network().unwrap_or_default()
        } else {
            self.prev_net = None;
            (0, 0)
        };

        self.set_graphics_enabled(needs.graphics);
        let pdh_sample = {
            let luid = self.gpu_adapter.as_ref().map(|(_, _, p, _)| p.as_str());
            self.gpu_pdh
                .as_mut()
                .map(|pdh| pdh.collect(luid))
                .unwrap_or_default()
        };
        let nvml_sample: NvmlSample = self
            .gpu_nvml
            .as_ref()
            .map(NvmlReader::read)
            .unwrap_or_default();
        let temperature = if needs.cpu_temperature { self.cpu_temperature.read(include_thermal_zones) } else { None };
        let (cpu_temp_c, thermal_zone_temp_c) = match temperature {
            Some(temperature::CpuTemperature::Processor(c)) => (Some(c), None),
            Some(temperature::CpuTemperature::ThermalZone(c)) => (None, Some(c)),
            None => (None, None),
        };
        let gpu_temp_c = self
            .gpu_adapter
            .as_ref()
            .and_then(|(_, _, _, luid)| read_gpu_temperature(*luid))
            .or(nvml_sample.temp_c);
        let combined_gpu_util = pdh_sample.util_percent.or(nvml_sample.util_percent);

        let (
            gpu_vram_used_gb,
            gpu_vram_total_gb,
            gpu_vram_percent,
            gpu_vram_used_mb,
            gpu_vram_delta_mb,
            gpu_shared_used_gb,
            gpu_util_percent,
        ) = if let Some((adapter, dedicated_total, _, _)) = &self.gpu_adapter {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: segment group 0 = DXGI_MEMORY_SEGMENT_GROUP_LOCAL.
            let dxgi_ok = unsafe {
                (adapter.vtable().query_video_memory_info)(adapter.as_raw(), 0, 0, &mut info)
            }
            .is_ok();
            let total = if *dedicated_total > 0 {
                *dedicated_total
            } else if let Some(nvml_total) = nvml_sample.mem_total_bytes {
                nvml_total
            } else if dxgi_ok {
                info.budget
            } else {
                0
            };
            // Prefer system-wide PDH `\GPU Adapter Memory(*)\Dedicated Usage` over DXGI
            // `QueryVideoMemoryInfo().current_usage`, because DXGI reports only this process's
            // own VRAM allocation (~20 MB) instead of total system VRAM usage.
            let used = pdh_sample
                .dedicated_bytes
                .or(nvml_sample.mem_used_bytes)
                .or_else(|| dxgi_ok.then_some(info.current_usage));
            let shared_gb = pdh_sample
                .shared_bytes
                .map(|b| (b as f64 / (1u64 << 30) as f64) as f32);
            if let Some(used_bytes) = used
                && total > 0
            {
                let gb = (1u64 << 30) as f64;
                let used_gb = (used_bytes as f64 / gb) as f32;
                let total_gb = (total as f64 / gb) as f32;
                let pct = ((used_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                let used_mb = ((used_bytes as f64 / (1024.0 * 1024.0)).round() as u64)
                    .min(u32::MAX as u64) as u32;
                let delta_mb = self.prev_vram_mb.map(|prev| {
                    (i64::from(used_mb) - prev).clamp(i32::MIN as i64, i32::MAX as i64) as i32
                });
                self.prev_vram_mb = Some(i64::from(used_mb));
                (
                    Some(used_gb),
                    Some(total_gb),
                    Some(pct),
                    Some(used_mb),
                    delta_mb,
                    shared_gb,
                    combined_gpu_util,
                )
            } else {
                (None, None, None, None, None, shared_gb, combined_gpu_util)
            }
        } else if let (Some(used_bytes), Some(total)) =
            (nvml_sample.mem_used_bytes, nvml_sample.mem_total_bytes)
            && total > 0
        {
            let gb = (1u64 << 30) as f64;
            let used_gb = (used_bytes as f64 / gb) as f32;
            let total_gb = (total as f64 / gb) as f32;
            let pct = ((used_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32;
            let used_mb = ((used_bytes as f64 / (1024.0 * 1024.0)).round() as u64)
                .min(u32::MAX as u64) as u32;
            let delta_mb = self.prev_vram_mb.map(|prev| {
                (i64::from(used_mb) - prev).clamp(i32::MIN as i64, i32::MAX as i64) as i32
            });
            self.prev_vram_mb = Some(i64::from(used_mb));
            (
                Some(used_gb),
                Some(total_gb),
                Some(pct),
                Some(used_mb),
                delta_mb,
                None,
                combined_gpu_util,
            )
        } else {
            (None, None, None, None, None, None, combined_gpu_util)
        };

        let push_u8 = |vec: &mut Vec<u8>, v: f32| {
            if vec.len() >= 18 {
                vec.remove(0);
            }
            vec.push(v.round().clamp(0.0, 100.0) as u8);
        };
        push_u8(&mut self.cpu_history, cpu_percent);
        push_u8(&mut self.mem_history, mem_percent);
        if let Some(gpu_u) = gpu_util_percent {
            push_u8(&mut self.gpu_history, gpu_u);
        }
        if let Some(vmb) = gpu_vram_used_mb {
            if self.vram_history_mb.len() >= 18 {
                self.vram_history_mb.remove(0);
            }
            self.vram_history_mb.push(vmb);
        }

        self.sample_seq = self.sample_seq.wrapping_add(1);

        PerfSnapshot {
            cpu_percent,
            cpu_delta,
            cpu_temp_c,
            thermal_zone_temp_c,
            mem_percent,
            mem_used_gb,
            mem_total_gb,
            mem_delta_mb,
            gpu_vram_used_gb,
            gpu_vram_total_gb,
            gpu_vram_percent,
            gpu_vram_used_mb,
            gpu_vram_delta_mb,
            gpu_shared_used_gb,
            gpu_util_percent,
            gpu_temp_c,
            net_down_bps,
            net_up_bps,
            cpu_history: self.cpu_history.clone(),
            mem_history: self.mem_history.clone(),
            gpu_history: self.gpu_history.clone(),
            vram_history_mb: self.vram_history_mb.clone(),
            sample_seq: self.sample_seq,
            updated_hms: local_hms(),
        }
    }
}

/// Formats bytes/sec concisely for widget cards (e.g. `0 B/s`, `12.4 KB/s`, `128 KB/s`, `3.4 MB/s`).
pub fn format_rate(bps: u64) -> String {
    if bps < 1024 {
        format!("{bps} B/s")
    } else if bps < 100 * 1024 {
        format!("{:.1} KB/s", bps as f64 / 1024.0)
    } else if bps < 1024 * 1024 {
        format!("{:.0} KB/s", bps as f64 / 1024.0)
    } else if bps < 1024 * 1024 * 1024 {
        format!("{:.1} MB/s", bps as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB/s", bps as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_delta_computes_busy_ratio() {
        // kernel delta = 100 (includes 75 idle), user delta = 25 => total 125, busy 50 => 40%
        let pct = cpu_percent_delta(1000, 2000, 500, 1075, 2100, 525);
        assert!((pct - 40.0).abs() < 0.01);
        assert_eq!(cpu_percent_delta(10, 20, 30, 10, 20, 30), 0.0);
    }

    #[test]
    fn gpu_luid_formats_pdh_prefix() {
        assert_eq!(
            gpu_luid_pdh_prefix(0x0001_3018),
            "luid_0x00000000_0x00013018_phys_"
        );
        assert_eq!(
            gpu_luid_pdh_prefix(((0x12u64 << 32) | 0xABCD_u64) as i64),
            "luid_0x00000012_0x0000abcd_phys_"
        );
        assert_eq!(
            gpu_engine_group_key(
                "pid_6140_luid_0x00000000_0x00013018_phys_0_eng_2_engtype_videodecode",
                "luid_0x00000000_0x00013018_phys_"
            ),
            Some("0_eng_2_engtype_videodecode")
        );
        assert_eq!(
            gpu_engine_group_key(
                "pid_6140_luid_0x00000000_0x00016a4c_phys_0_eng_0_engtype_3d",
                "luid_0x00000000_0x00013018_phys_"
            ),
            None
        );
        assert_eq!(format_rate(512), "512 B/s");
        assert_eq!(format_rate(12_800), "12.5 KB/s");
        assert_eq!(format_rate(256 * 1024), "256 KB/s");
    }

    #[test]
    fn sample_for_widgets_populates_live_system_metrics() {
        let mut sampler = PerfSampler::new();
        sampler.prime(PerfSensors::ALL);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let snap = sampler.sample_for_widgets(PerfSensors::ALL);
        assert!(snap.mem_total_gb > 0.0);
        assert!(snap.sample_seq >= 1);
    }
}
