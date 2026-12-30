//! cpal 输入/输出设备枚举与按选中 ID 解析设备。

use std::collections::BTreeMap;

use cpal::traits::{DeviceTrait, HostTrait};

/// 设置页下拉中代表系统默认设备的稳定 ID。
pub const DEFAULT_DEVICE_ID: &str = "__system_default__";

/// 客户端可见的音频设备。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    /// 稳定选择 ID（同名设备追加 `#2` 等后缀）。
    pub id: String,
    /// 设置页展示名称。
    pub name: String,
}

fn infos_from_names(names: &[String]) -> Vec<AudioDevice> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let count = counts.entry(name.as_str()).or_insert(0);
        *count += 1;
        let n = *count;
        let id = if n == 1 {
            name.clone()
        } else {
            format!("{name}#{n}")
        };
        let label = if n == 1 {
            name.clone()
        } else {
            format!("{name} ({n})")
        };
        out.push(AudioDevice { id, name: label });
    }
    out
}

fn collect_devices(devices: impl Iterator<Item = cpal::Device>) -> Vec<(AudioDevice, cpal::Device)> {
    let devices: Vec<cpal::Device> = devices.collect();
    let names: Vec<String> = devices
        .iter()
        .map(|device| device.name().unwrap_or_else(|_| "未知设备".to_string()))
        .collect();
    let infos = infos_from_names(&names);
    infos.into_iter().zip(devices).collect()
}

/// 枚举当前系统输入设备名称（保持驱动返回顺序）。
pub fn list_input_devices() -> Vec<AudioDevice> {
    let host = cpal::default_host();
    match host.input_devices() {
        Ok(devices) => collect_devices(devices)
            .into_iter()
            .map(|(info, _)| info)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 枚举当前系统输出设备名称（保持驱动返回顺序）。
pub fn list_output_devices() -> Vec<AudioDevice> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(devices) => collect_devices(devices)
            .into_iter()
            .map(|(info, _)| info)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 按选择 ID 查找输入设备；空选择或找不到时回退系统默认输入设备。
pub fn find_input_device(device_id: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(want) = device_id {
        if let Ok(devices) = host.input_devices() {
            if let Some((_, device)) = collect_devices(devices)
                .into_iter()
                .find(|(info, _)| info.id == want)
            {
                return Some(device);
            }
        }
    }
    host.default_input_device()
}

/// 按选择 ID 查找输出设备；空选择或找不到时回退系统默认输出设备。
pub fn find_output_device(device_id: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(want) = device_id {
        if let Ok(devices) = host.output_devices() {
            if let Some((_, device)) = collect_devices(devices)
                .into_iter()
                .find(|(info, _)| info.id == want)
            {
                return Some(device);
            }
        }
    }
    host.default_output_device()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_device_names_get_stable_unique_ids() {
        let names = vec![
            "麦克风".to_string(),
            "麦克风".to_string(),
            "USB 麦克风".to_string(),
        ];
        let infos = infos_from_names(&names);
        assert_eq!(infos[0].id, "麦克风");
        assert_eq!(infos[0].name, "麦克风");
        assert_eq!(infos[1].id, "麦克风#2");
        assert_eq!(infos[1].name, "麦克风 (2)");
        assert_eq!(infos[2].id, "USB 麦克风");
    }
}
