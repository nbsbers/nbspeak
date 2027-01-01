//! 客户端本地音频偏好：`%LOCALAPPDATA%\nbspeak\audio_prefs.json`，含 user_id 音量 0..=200。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MEMBER_VOLUME_DEFAULT: u8 = 100;
pub const MEMBER_VOLUME_MIN: u8 = 0;
pub const MEMBER_VOLUME_MAX: u8 = 200;
pub const MEMBER_VOLUME_STEP: u8 = 10;

/// 共享系统声音音量默认 100%，范围 0..=200%，步长 10%。
pub const SHARE_VOLUME_DEFAULT: u8 = 100;
pub const SHARE_VOLUME_MIN: u8 = 0;
pub const SHARE_VOLUME_MAX: u8 = 200;
pub const SHARE_VOLUME_STEP: u8 = 10;

fn default_denoise_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPrefs {
    #[serde(default)]
    pub member_volumes: BTreeMap<String, u8>,
    #[serde(default)]
    pub share_volumes: BTreeMap<String, u8>,
    #[serde(default)]
    pub input_device: Option<String>,
    #[serde(default)]
    pub output_device: Option<String>,
    #[serde(default = "default_denoise_enabled")]
    pub denoise_enabled: bool,
}

impl Default for AudioPrefs {
    fn default() -> Self {
        AudioPrefs {
            member_volumes: BTreeMap::new(),
            share_volumes: BTreeMap::new(),
            input_device: None,
            output_device: None,
            denoise_enabled: true,
        }
    }
}

impl AudioPrefs {
    pub fn path_in(root: &Path) -> PathBuf {
        root.join("audio_prefs.json")
    }

    /// 缺失/损坏一律回退默认；版本升级新增字段用 serde 默认值补齐。
    pub fn load(root: &Path) -> AudioPrefs {
        let path = Self::path_in(root);
        let Ok(bytes) = std::fs::read(&path) else {
            return AudioPrefs::default();
        };
        match serde_json::from_slice::<AudioPrefs>(&bytes) {
            Ok(mut prefs) => {
                prefs.member_volumes.retain(|_, v| *v <= MEMBER_VOLUME_MAX);
                prefs.share_volumes.retain(|_, v| *v <= SHARE_VOLUME_MAX);
                prefs
            }
            Err(_) => AudioPrefs::default(),
        }
    }

    pub fn save(&self, root: &Path) -> Result<(), String> {
        std::fs::create_dir_all(root).map_err(|e| format!("创建目录失败：{e}"))?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| format!("序列化失败：{e}"))?;
        let path = Self::path_in(root);
        let tmp = root.join("audio_prefs.json.tmp");
        std::fs::write(&tmp, &bytes).map_err(|e| format!("写入失败：{e}"))?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&path, &bytes).map_err(|e| format!("替换失败：{e}"))?;
        }
        Ok(())
    }

    pub fn volume_for(&self, user_id: &str) -> u8 {
        self.member_volumes
            .get(user_id)
            .copied()
            .unwrap_or(MEMBER_VOLUME_DEFAULT)
    }

    pub fn set_volume(&mut self, user_id: &str, volume: u8) -> u8 {
        let clamped = volume.min(MEMBER_VOLUME_MAX);
        if clamped == MEMBER_VOLUME_DEFAULT {
            self.member_volumes.remove(user_id);
        } else {
            self.member_volumes.insert(user_id.to_string(), clamped);
        }
        clamped
    }

    /// 某共享者的共享系统声音音量百分比（默认 100%）。
    pub fn share_volume_for(&self, user_id: &str) -> u8 {
        self.share_volumes
            .get(user_id)
            .copied()
            .unwrap_or(SHARE_VOLUME_DEFAULT)
    }

    /// 设置某共享者的共享系统声音音量（clamp 到 200）；默认 100 不写入 map。
    pub fn set_share_volume(&mut self, user_id: &str, volume: u8) -> u8 {
        let clamped = volume.min(SHARE_VOLUME_MAX);
        if clamped == SHARE_VOLUME_DEFAULT {
            self.share_volumes.remove(user_id);
        } else {
            self.share_volumes.insert(user_id.to_string(), clamped);
        }
        clamped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nbspeak-audio-prefs-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_and_corrupt_files_fall_back_to_default() {
        let root = temp_root("corrupt");
        let prefs = AudioPrefs::load(&root);
        assert_eq!(prefs.volume_for("u1"), 100);
        assert!(prefs.denoise_enabled);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(AudioPrefs::path_in(&root), b"not json").unwrap();
        let prefs = AudioPrefs::load(&root);
        assert_eq!(prefs.volume_for("u1"), 100);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_and_reload_preserves_member_volumes_and_defaults() {
        let root = temp_root("roundtrip");
        let mut prefs = AudioPrefs::default();
        assert_eq!(prefs.set_volume("u1", 40), 40);
        assert_eq!(prefs.set_volume("u2", 200), 200);
        assert_eq!(prefs.set_volume("u3", 100), 100);
        prefs.save(&root).unwrap();
        let loaded = AudioPrefs::load(&root);
        assert_eq!(loaded.volume_for("u1"), 40);
        assert_eq!(loaded.volume_for("u2"), 200);
        assert_eq!(loaded.volume_for("u3"), 100);
        assert_eq!(loaded.volume_for("unknown"), 100);
        let raw = std::fs::read_to_string(AudioPrefs::path_in(&root)).unwrap();
        assert!(raw.contains("u1") && raw.contains("40"));
        assert!(!raw.contains("u3"), "默认值不写入");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_and_reload_preserves_selected_devices_and_defaults_to_none() {
        let root = temp_root("devices");
        let mut prefs = AudioPrefs::default();
        assert_eq!(prefs.input_device, None);
        assert_eq!(prefs.output_device, None);
        prefs.input_device = Some("USB 麦克风".to_string());
        prefs.output_device = Some("头戴式耳机".to_string());
        prefs.save(&root).unwrap();
        let loaded = AudioPrefs::load(&root);
        assert_eq!(loaded.input_device.as_deref(), Some("USB 麦克风"));
        assert_eq!(loaded.output_device.as_deref(), Some("头戴式耳机"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clamped_above_range() {
        let mut prefs = AudioPrefs::default();
        assert_eq!(prefs.set_volume("u1", 255), 200);
    }

    #[test]
    fn denoise_switch_persists_and_old_files_default_enabled() {
        let root = temp_root("processing");
        let mut prefs = AudioPrefs::default();
        assert!(prefs.denoise_enabled);
        prefs.denoise_enabled = false;
        prefs.save(&root).unwrap();
        let loaded = AudioPrefs::load(&root);
        assert!(!loaded.denoise_enabled);

        std::fs::write(
            AudioPrefs::path_in(&root),
            br#"{"member_volumes":{"u1":50},"input_device":null,"output_device":null,"mic_chain":[{"node":"denoise","enabled":false}],"denoise_model":"hybrid48","denoise_backend":"tflite"}"#,
        )
        .unwrap();
        let loaded = AudioPrefs::load(&root);
        assert!(loaded.denoise_enabled);
        assert_eq!(loaded.volume_for("u1"), 50);
        let mut sanitized = loaded;
        sanitized.denoise_enabled = false;
        sanitized.save(&root).unwrap();
        let reloaded = std::fs::read_to_string(AudioPrefs::path_in(&root)).unwrap();
        assert!(!reloaded.contains("hybrid48"));
        assert!(!reloaded.contains("mic_chain"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn share_volume_constants_default_step_and_range() {
        assert_eq!(SHARE_VOLUME_DEFAULT, 100);
        assert_eq!(SHARE_VOLUME_MAX, 200);
        assert_eq!(SHARE_VOLUME_STEP, 10);
        let prefs = AudioPrefs::default();
        assert!(prefs.share_volumes.is_empty());
        assert_eq!(prefs.share_volume_for("u1"), SHARE_VOLUME_DEFAULT);
    }

    #[test]
    fn old_json_without_share_volumes_loads_empty_defaults_100() {
        let root = temp_root("share-old");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            AudioPrefs::path_in(&root),
            br#"{"member_volumes":{"u1":40},"input_device":null,"output_device":null,"denoise_enabled":true}"#,
        )
        .unwrap();
        let loaded = AudioPrefs::load(&root);
        assert!(loaded.share_volumes.is_empty());
        assert_eq!(loaded.share_volume_for("u1"), 100);
        assert_eq!(loaded.share_volume_for("unknown"), 100);
        assert_eq!(loaded.volume_for("u1"), 40);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_and_reload_preserves_share_volumes_by_user_id() {
        let root = temp_root("share-roundtrip");
        let mut prefs = AudioPrefs::default();
        assert_eq!(prefs.set_share_volume("s1", 60), 60);
        assert_eq!(prefs.set_share_volume("s2", 200), 200);
        assert_eq!(prefs.set_share_volume("s3", 100), 100);
        prefs.set_volume("m1", 40);
        prefs.save(&root).unwrap();
        let loaded = AudioPrefs::load(&root);
        assert_eq!(loaded.share_volume_for("s1"), 60);
        assert_eq!(loaded.share_volume_for("s2"), 200);
        assert_eq!(loaded.share_volume_for("s3"), 100);
        assert_eq!(loaded.share_volume_for("unknown"), 100);
        assert_eq!(loaded.volume_for("m1"), 40);
        let raw = std::fs::read_to_string(AudioPrefs::path_in(&root)).unwrap();
        assert!(raw.contains("s1") && raw.contains("60"));
        assert!(!raw.contains("s3"), "默认共享音量不写入 map");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn share_volume_is_clamped_to_max() {
        let mut prefs = AudioPrefs::default();
        assert_eq!(prefs.set_share_volume("s1", 255), 200);
        assert_eq!(prefs.share_volume_for("s1"), 200);
        assert_eq!(prefs.set_share_volume("s1", 100), 100);
        assert!(!prefs.share_volumes.contains_key("s1"));
        // 旧文件中的超限值在 load 时被丢弃
        let root = temp_root("share-clamp-load");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            AudioPrefs::path_in(&root),
            br#"{"share_volumes":{"bad":201,"ok":150}}"#,
        )
        .unwrap();
        let loaded = AudioPrefs::load(&root);
        assert_eq!(loaded.share_volume_for("bad"), 100);
        assert_eq!(loaded.share_volume_for("ok"), 150);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prefs_file_does_not_touch_identity_files() {
        let root = temp_root("isolation");
        let mut prefs = AudioPrefs::default();
        prefs.set_volume("u1", 80);
        prefs.save(&root).unwrap();
        assert!(!root.join("profile.json").exists());
        assert!(!std::fs::read_to_string(root.join("audio_prefs.json")).unwrap().contains("token"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
