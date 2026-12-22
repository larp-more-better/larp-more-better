//! Chinese glyph source and rendering of variable display labels.
//! This layer never changes the value supplied to the game or the settings file.
mod catalog;
pub use catalog::caption;

use crate::text::Weight;
use fontdue::{Font, FontSettings};
use std::fmt::{self, Write};
use std::sync::OnceLock;

pub(crate) fn system_face(weight: Weight) -> Option<&'static Font> {
    // The Windows overlay runs on the host. Reuse installed fonts, and
    // fall back to the original Latin UI if either face is unavailable.
    if !cfg!(windows) {
        return None;
    }
    static NORMAL: OnceLock<Option<Font>> = OnceLock::new();
    static HEAVY: OnceLock<Option<Font>> = OnceLock::new();
    let (slot, names) = match weight {
        Weight::Regular => (&NORMAL, ["msyh.ttc", "simhei.ttf", "simsun.ttc"]),
        Weight::Semibold => (&HEAVY, ["msyhbd.ttc", "msyh.ttc", "simhei.ttf"]),
    };
    slot.get_or_init(|| {
        let fonts = std::path::PathBuf::from(std::env::var_os("SystemRoot")?).join("Fonts");
        for leaf in names {
            let Ok(data) = std::fs::read(fonts.join(leaf)) else {
                continue;
            };
            let spec = FontSettings {
                load_substitutions: false,
                ..Default::default()
            };
            if let Ok(face) = Font::from_bytes(data, spec)
                && "中设置帧".chars().all(|c| face.lookup_glyph_index(c) != 0)
            {
                return Some(face);
            }
        }
        None
    })
    .as_ref()
}

// The HUD is rendered every frame. Use bounded stack scratch for dynamic
// displays; if a path or a user-provided label is too long, preserve it.
pub(super) struct Scratch {
    data: [u8; 768],
    used: usize,
}

impl Write for Scratch {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.used + text.len();
        self.data
            .get_mut(self.used..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.used = end;
        Ok(())
    }
}

impl Scratch {
    pub(super) fn new() -> Self {
        Self {
            data: [0; 768],
            used: 0,
        }
    }

    pub(super) fn render<'a>(&'a mut self, s: &'a str) -> &'a str {
        let hit = caption(s);
        if hit != s || s.is_empty() {
            return hit;
        }
        if self.expand(s).is_ok() && self.used != 0 {
            std::str::from_utf8(&self.data[..self.used]).unwrap_or(s)
        } else {
            s
        }
    }

    fn expand(&mut self, s: &str) -> fmt::Result {
        if let Some(n) = s.strip_suffix(" settings need a game restart to apply") {
            return write!(self, "有 {n} 项设置需重启游戏才能生效");
        }
        if let Some(key) = s.strip_prefix("Search: ") {
            return write!(self, "搜索  {key}");
        }
        if let Some(file) = s.strip_prefix("Screenshot saved to ") {
            return write!(self, "截图已保存到 {file}");
        }
        if let Some(msg) = s.strip_prefix("Couldn't save screenshot: ") {
            return write!(self, "截图保存失败  {msg}");
        }
        if let Some(file) = s.strip_prefix("Preset exported to ") {
            return write!(self, "预设已导出到 {file}");
        }
        if let Some(file) = s
            .strip_prefix("Saved ")
            .and_then(|n| n.strip_suffix(" — Saved locally, nothing is uploaded automatically."))
        {
            return write!(self, "已保存到本机 {file}，不会自动上传。");
        }
        if let Some((label, value)) = s
            .strip_prefix("Couldn't change ")
            .and_then(|p| p.split_once(", kept "))
        {
            return write!(self, "无法修改{}，已保留{}", caption(label), caption(value));
        }
        if let Some(label) = s.strip_suffix(" changed but couldn't be saved") {
            return write!(self, "{}已更改，但未能保存", caption(label));
        }
        if let Some((label, setting)) = s
            .strip_prefix("Auto-Fix: ")
            .and_then(|p| p.split_once(" turned "))
        {
            return write!(self, "已自动将{}调整为{}", caption(label), caption(setting));
        }
        if let Some(n) = s
            .strip_prefix("Auto-Fix changed ")
            .and_then(|p| p.strip_suffix(" settings"))
        {
            return write!(self, "已自动修复 {n} 项设置");
        }
        if let Some(q) = s
            .strip_prefix("Beer RR on: DLSS + Ray Reconstruction + RT ")
            .and_then(|p| p.strip_suffix(" (restart to apply)"))
        {
            return write!(
                self,
                "已启用 Beer RR 和光线重建，光追质量为{}。重启生效。",
                caption(q)
            );
        }
        if let Some(n) = s.strip_suffix(" Unlocked") {
            return write!(self, "已解锁 {n}");
        }
        if let Some((name, count)) = s.split_once(" (")
            && count.ends_with(')')
            && caption(name) != name
        {
            return write!(self, "{} ({count}", caption(name));
        }
        if let Some((name, mode)) = s
            .strip_prefix("External mod active (")
            .and_then(|s| s.split_once(") — LMB toasts "))
        {
            return write!(
                self,
                "已检测到外部模组 {name}，LMB 通知{}",
                match mode {
                    "Off" => "已关闭",
                    "forced On" => "强制显示",
                    _ => "自动暂停",
                }
            );
        }
        let (prefix, rest) = s.split_once(" · +").unwrap_or((s, ""));
        for (word, localized) in [(" blocked", "不可用"), (" adjusted", "已调整")] {
            if let Some(name) = prefix.strip_suffix(word) {
                write!(self, "{}{}", caption(name), localized)?;
                if let Some(n) = rest.strip_suffix(" more") {
                    write!(self, "，另有 {n} 项")?;
                }
                return Ok(());
            }
        }
        if let Some((sr, fg)) = s.split_once("  |  ")
            && !sr.starts_with("GPU")
        {
            write!(self, "{}  |  ", caption(sr))?;
            return self.fg(fg);
        }
        if s.starts_with("Frame generation off")
            || s.contains("× paused")
            || s.contains(" fell back to 1×")
            || s.contains(" fps cap")
        {
            return self.fg(s);
        }
        if let Some((rate, memory)) = s.split_once(" | VRAM ") {
            write!(self, "{rate} | 显存 ")?;
            if let Some((video, sys)) = memory.split_once(" | RAM ") {
                return write!(self, "{video} | 内存 {sys}");
            }
            return self.write_str(memory);
        }
        if let Some((rate, sys)) = s.split_once(" | RAM ") {
            return write!(self, "{rate} | 内存 {sys}");
        }
        if let Some(f) = s.strip_prefix("1% low ") {
            return write!(self, "1% 低帧 {f}");
        }
        if let Some(h) = s.strip_suffix(" nits") {
            if let Some((main, nits)) = h.split_once(" Hz Fixed · HDR ") {
                return write!(self, "{main} Hz 固定 · HDR {nits} 尼特");
            }
            return write!(self, "{h} 尼特");
        }
        if let Some(x) = s.strip_suffix(" Hz Fixed · SDR") {
            return write!(self, "{x} Hz 固定 · SDR");
        }
        Ok(())
    }

    fn fg(&mut self, s: &str) -> fmt::Result {
        let (state, limit) = s.split_once(" · Reflex ").unwrap_or((s, ""));
        if let Some(name) = state.strip_suffix(" paused") {
            write!(self, "{name} 已暂停")?;
        } else if let Some(name) = state.strip_suffix(" fell back to 1×") {
            write!(self, "{name} 已回退至 1×")?;
        } else {
            self.write_str(caption(state))?;
        }
        if let Some(n) = limit.strip_suffix(" fps cap") {
            write!(self, " · Reflex 限帧 {n} FPS")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_variable_parts_preserve_metrics_and_names() {
        for (source, expected) in [
            ("Keep playing or ", "可继续游戏，也可选择 "),
            (
                "2 settings need a game restart to apply",
                "有 2 项设置需重启游戏才能生效",
            ),
            ("1% low  27->54 FPS", "1% 低帧  27->54 FPS"),
            (
                "38->76 FPS | VRAM 10.0/31.4G | RAM 18.4G",
                "38->76 FPS | 显存 10.0/31.4G | 内存 18.4G",
            ),
            (
                "DLSS L  |  Streamline 2× · Reflex 118 fps cap",
                "DLSS L  |  Streamline 2× · Reflex 限帧 118 FPS",
            ),
            ("Search: 光线", "搜索  光线"),
            (
                "Screenshot saved to captures/图片/1.png",
                "截图已保存到 captures/图片/1.png",
            ),
            ("NVIDIA Reflex", "NVIDIA Reflex"),
            (
                "GPU  11.1 ms  |  CPU  7.3 ms",
                "GPU  11.1 ms  |  CPU  7.3 ms",
            ),
        ] {
            assert_eq!(Scratch::new().render(source), expected);
        }
    }

    #[test]
    fn overlong_external_text_stays_intact() {
        let path = format!("Screenshot saved to {}", "界".repeat(300));
        assert_eq!(Scratch::new().render(&path), path);
    }
}
