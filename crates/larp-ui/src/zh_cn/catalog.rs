//! Static overlay captions. Keys are the original visible labels, never config values.
//! Preserve product names, metrics, key bindings and unrecognized text.

pub fn caption(source: &str) -> &str {
    match source {
        "(clamped)" => "（已限制）",
        "1 level down" => "降低一级",
        "1 setting needs a game restart to apply" => "有 1 项设置需重启游戏才能生效",
        "1% LOW" => "1% 低帧",
        "100 nits" => "100 尼特",
        "100% is the game's standard strength." => "100% 为游戏原始强度。",
        "100% keeps its original size." => "100% 为原始大小。",
        "1000 nits" => "1000 尼特",
        "10000 nits" => "10000 尼特",
        "1100 nits" => "1100 尼特",
        "120 nits" => "120 尼特",
        "1200 nits" => "1200 尼特",
        "1300 nits" => "1300 尼特",
        "1400 nits" => "1400 尼特",
        "150 nits" => "150 尼特",
        "1500 nits" => "1500 尼特",
        "1600 nits" => "1600 尼特",
        "16x Anisotropic Filtering" | "16x anisotropic filtering" => "16 倍各向异性过滤",
        "1700 nits" => "1700 尼特",
        "180 nits" => "180 尼特",
        "1800 nits" => "1800 尼特",
        "1900 nits" => "1900 尼特",
        "2 levels down" => "降低两级",
        "200 nits" => "200 尼特",
        "200 nits is reference; adjust live to match room lighting." => {
            "参考值为 200 尼特，可随环境光实时调整。"
        }
        "2000 nits" => "2000 尼特",
        "203 nits" => "203 尼特",
        "2100 nits" => "2100 尼特",
        "220 nits" => "220 尼特",
        "2200 nits" => "2200 尼特",
        "2300 nits" => "2300 尼特",
        "2400 nits" => "2400 尼特",
        "250 nits" => "250 尼特",
        "2500 nits" => "2500 尼特",
        "2600 nits" => "2600 尼特",
        "2700 nits" => "2700 尼特",
        "2800 nits" => "2800 尼特",
        "2900 nits" => "2900 尼特",
        "300 nits" => "300 尼特",
        "3000 nits" => "3000 尼特",
        "3100 nits" => "3100 尼特",
        "3200 nits" => "3200 尼特",
        "3300 nits" => "3300 尼特",
        "3400 nits" => "3400 尼特",
        "350 nits" => "350 尼特",
        "3500 nits" => "3500 尼特",
        "3600 nits" => "3600 尼特",
        "3700 nits" => "3700 尼特",
        "3800 nits" => "3800 尼特",
        "3900 nits" => "3900 尼特",
        "3x and higher need the MFG Unlocker enabled and Frame Warp off on RTX 40" => {
            "RTX 40 启用 3× 及以上需兼容组件，并关闭帧扭曲。"
        }
        "400 nits" => "400 尼特",
        "4000 nits" => "4000 尼特",
        "4100 nits" => "4100 尼特",
        "4200 nits" => "4200 尼特",
        "4300 nits" => "4300 尼特",
        "4400 nits" => "4400 尼特",
        "450 nits" => "450 尼特",
        "4500 nits" => "4500 尼特",
        "4600 nits" => "4600 尼特",
        "4700 nits" => "4700 尼特",
        "4800 nits" => "4800 尼特",
        "4900 nits" => "4900 尼特",
        "500 nits" => "500 尼特",
        "5000 nits" => "5000 尼特",
        "5100 nits" => "5100 尼特",
        "5200 nits" => "5200 尼特",
        "5300 nits" => "5300 尼特",
        "5400 nits" => "5400 尼特",
        "5500 nits" => "5500 尼特",
        "5600 nits" => "5600 尼特",
        "5700 nits" => "5700 尼特",
        "5800 nits" => "5800 尼特",
        "5900 nits" => "5900 尼特",
        "600 nits" => "600 尼特",
        "6000 nits" => "6000 尼特",
        "6100 nits" => "6100 尼特",
        "6200 nits" => "6200 尼特",
        "6300 nits" => "6300 尼特",
        "6400 nits" => "6400 尼特",
        "6500 nits" => "6500 尼特",
        "6600 nits" => "6600 尼特",
        "6700 nits" => "6700 尼特",
        "6800 nits" => "6800 尼特",
        "6900 nits" => "6900 尼特",
        "700 nits" => "700 尼特",
        "7000 nits" => "7000 尼特",
        "7100 nits" => "7100 尼特",
        "7200 nits" => "7200 尼特",
        "7300 nits" => "7300 尼特",
        "7400 nits" => "7400 尼特",
        "7500 nits" => "7500 尼特",
        "7600 nits" => "7600 尼特",
        "7700 nits" => "7700 尼特",
        "7800 nits" => "7800 尼特",
        "7900 nits" => "7900 尼特",
        "80 nits" => "80 尼特",
        "800 nits" => "800 尼特",
        "8000 nits" => "8000 尼特",
        "8100 nits" => "8100 尼特",
        "8200 nits" => "8200 尼特",
        "8300 nits" => "8300 尼特",
        "8400 nits" => "8400 尼特",
        "8500 nits" => "8500 尼特",
        "8600 nits" => "8600 尼特",
        "8700 nits" => "8700 尼特",
        "8800 nits" => "8800 尼特",
        "8900 nits" => "8900 尼特",
        "900 nits" => "900 尼特",
        "9000 nits" => "9000 尼特",
        "9100 nits" => "9100 尼特",
        "9200 nits" => "9200 尼特",
        "9300 nits" => "9300 尼特",
        "9400 nits" => "9400 尼特",
        "9500 nits" => "9500 尼特",
        "9600 nits" => "9600 尼特",
        "9700 nits" => "9700 尼特",
        "9800 nits" => "9800 尼特",
        "9900 nits" => "9900 尼特",
        "A cap keeps motion steady and fans quieter." => "适当限帧可稳定帧间隔，降低风扇噪声。",
        "Achievement unlocked" => "成就已解锁",
        "Achievements" => "成就",
        "Adds a little input delay, so it works best above 60 FPS." => {
            "会略增输入延迟，建议基础帧率超过 60 FPS。"
        }
        "Adds extra frames between real ones so motion looks smoother." => {
            "在实际渲染帧之间补帧，让运动更流畅。"
        }
        "Adds fine noise to reduce bands in HDR gradients." => {
            "加入细微噪声，减少 HDR 渐变中的色带。"
        }
        "Adds geometry to tree trunks and branches." => "增加树干和枝条的几何细节。",
        "Adds trigger resistance and effects on a DualSense." => "启用扳机阻力及动态反馈。",
        "adjusted" => "已调整",
        "Adjusts how bright colors fade toward white." => "调节明亮色彩逐渐过渡到白色的程度。",
        "Adjusts how closely bright colors keep their hue." => "调节高亮区域保留原有色相的程度。",
        "Adjusts how strongly the game's color grade is applied." => "调整游戏调色效果的应用强度。",
        "Adjusts saturation compensation in the HDR grade." => "调整 HDR 调色时的饱和度补偿。",
        "Adjusts the overall brightness of the HDR scene." => "调整 HDR 场景的整体亮度。",
        "Adjusts where the tone mapper clips bright whites." => "设置色调映射中高光截断的位置。",
        "Advanced" => "高级",
        "Aim & speed vignette" => "瞄准和高速移动暗角",
        "Aim vignette" => "瞄准暗角",
        "All" => "全部",
        "All achievements unlocked!" => "已解锁全部成就！",
        "Allow Frame Warp with frame generation" => "插帧时启用帧扭曲",
        "Also off when Vignette is off. Next start." => "关闭暗角后此项也会停用，下次启动生效。",
        "Ambient lighting quality" => "环境光质量",
        "Applied live" => "已立即应用",
        "Applies at the next frame reset." => "下次重置帧历史时生效。",
        "Applies live while HDR grading is active." => "启用 HDR 调色时立即生效。",
        "Applies on foot and while driving." => "步行和驾驶时均可使用。",
        "Applies to heat shimmer around vehicles and scenery." => "影响车辆和场景周围的热浪效果。",
        "Asynchronous compute" => "异步计算",
        "Auto" | "auto" => "自动",
        "Auto (1.5 s)" => "自动（1.5 秒）",
        "Auto (VRR)" => "自动（VRR）",
        "Auto (VRR) caps just under a variable refresh range." => {
            "自动将帧率限制在可变刷新率上限略下方。"
        }
        "Auto chooses a backend for your upscaler and hardware." => {
            "自动根据显卡和超分引擎选择后端。"
        }
        "Auto chooses a preset based on the DLSS quality mode." => {
            "自动模式会根据超分档位选择模型。"
        }
        "Auto follows the controller or keyboard you used last." => {
            "自动跟随最近使用的键盘或手柄。"
        }
        "Auto follows Upscale Quality." => "自动跟随超分档位。",
        "Auto HDR" => "自动 HDR",
        "Auto waits 1.5 s after you move the mouse." => "自动模式会在停止移动鼠标 1.5 秒后回正。",
        "Auto-Fix" => "自动修复",
        "Auto-Fix undone" => "已撤销自动修复",
        "Automatic HDR detection" => "自动检测 HDR",
        "Background FPS" => "后台帧率",
        "Balanced" => "平衡",
        "Beer RR (Raw Reflections)" => "Beer RR 原始反射",
        "Beer RR on: DLSS + Ray Reconstruction (restart to apply)" => {
            "已启用 Beer RR、DLSS 和光线重建，重启后生效。"
        }
        "blocked" => "受限",
        "boost" => "增强",
        "Boost goes a bit further at the cost of a little more power." => {
            "增强模式可进一步降低延迟，功耗也会略增。"
        }
        "Boot Hint" => "启动提示",
        "Borderless" => "无边框",
        "Bottom Center" => "底部居中",
        "Bottom Left" => "左下角",
        "Bottom Right" => "右下角",
        "bottom-left" => "左下角",
        "bottom-right" => "右下角",
        "Brightens or darkens the finished picture." => "调亮或调暗最终画面。",
        "Brighter highlights and richer colour on an HDR screen." => {
            "在 HDR 屏幕上呈现更亮的高光和更丰富的色彩。"
        }
        "Brightness of dark areas; 15 is the game's default." => "调整暗部亮度，游戏默认值为 15。",
        "Bronze" => "青铜",
        "Btm center" => "底部居中",
        "Btm Ctr" => "底部居中",
        "Btm left" => "左下角",
        "Btm Right" => "右下角",
        "Bug Bundle (Ctrl+F12)" => "诊断包 (Ctrl+F12)",
        "Button Prompts" | "Button prompts" => "按键图标",
        "Camera data sent to DLSS Frame Generation." => "选择传给 DLSS 帧生成的镜头数据。",
        "Caps how many frames the game draws each second." => "限制游戏每秒实际渲染的帧数。",
        "Caps textures and pools at a share of the GPU's memory." => {
            "按显存总量的百分比限制纹理和资源池大小。"
        }
        "Capturing bug bundle..." => "正在收集诊断信息…",
        "centered" => "居中",
        "Centered keeps the original placement." => "居中可保留原来的位置。",
        "Change" => "调整",
        "Changes apply immediately." => "立即应用更改。",
        "Changes apply live without restarting the game." => "即时应用，无需重启。",
        "Changes apply straight away." => "修改后立即生效。",
        "Changes brightness in the darkest parts of the scene." => "调整场景中最暗区域的亮度。",
        "Changes brightness in the lightest parts of the scene." => "调整场景中最亮区域的亮度。",
        "Changes color intensity in bright highlights." => "调整高光部分的色彩浓度。",
        "Changes how much the edges of the picture darken." => "调节画面边缘的暗化程度。",
        "Changes overall color intensity in the HDR scene." => "调整整个 HDR 画面的色彩浓度。",
        "Changes the difference between light and dark tones." => "调整明暗之间的差异。",
        "Changes the size of the radar at the bottom left." => "调整左下角雷达的大小。",
        "Chapters 1-3 are naturally dry. Applies live." => "前 3 章气候本就干燥。立即生效。",
        "Chapters 1-3 are naturally dry. Takes effect next start." => {
            "前 3 章气候本就干燥。下次启动生效。"
        }
        "Check for updates" => "检查更新",
        "Chinese (Simplified)" => "简体中文",
        "Choose a backend here and restart to apply it." => "手动选择后需重启游戏。",
        "Choose the modern bar or the v0.6.3 frosted glass HUD." => {
            "选择现代信息条或旧版毛玻璃面板。"
        }
        "Chooses how the game window fills the screen." => "选择游戏窗口在屏幕上的显示方式。",
        "Chooses the color model used for hue correction." => "选择用于校正色相的色彩模型。",
        "Chooses the DLSS Ray Reconstruction model." => "选择 DLSS 光线重建使用的模型。",
        "Chooses the filter that sharpens the upscaled image." => {
            "选择超分辨率画面使用的锐化滤镜。"
        }
        "Chooses the gamma correction applied to the grade." => "选择调色时使用的伽马校正方式。",
        "Chooses which button icons the game shows." => "选择游戏中显示的按键图标。",
        "Classic" => "经典",
        "Classic (v0.6.3)" => "经典（v0.6.3）",
        "Classic shows feature chips and an expanded frametime graph." => {
            "经典样式可显示功能标签及详细帧时间图。"
        }
        "Close" => "关闭",
        "Compact" => "精简",
        "COMPILING PIPELINES" => "正在编译管线",
        "Console base profile" => "主机基础预设",
        "Continue playing to unlock this secret achievement." => "继续游戏以解锁这项隐藏成就。",
        "Controller Menu Chord" => "手柄菜单组合键",
        "Controller overlay shortcut" => "手柄菜单快捷键",
        "Controls" => "操控",
        "Controls how much fast movement blurs." => "调整快速移动时的模糊程度。",
        "Controls midtone and non-peak brightness in HDR." => "控制 HDR 的中间调和非峰值亮度。",
        "Couldn't export the preset" => "预设导出失败",
        "Couldn't save the bug bundle" => "无法保存诊断包",
        "Crisp" => "清晰",
        "Custom" => "自定义",
        "Cuts the delay between pressing a button and seeing it happen." => {
            "缩短操作到画面响应之间的延迟。"
        }
        "Damage models" => "损伤模型",
        "Darkens edges when aiming or moving fast." => "瞄准或高速移动时使画面边缘变暗。",
        "de" => "德语",
        "Decal quality" => "贴花质量",
        "Decoration texture shift" => "装饰纹理降采样",
        "Deep surface quality" => "深层表面质量",
        "Default" => "默认",
        "Default (stock)" => "默认（原版）",
        "Default follows the engine's preset." => "默认沿用引擎预设。",
        "Default follows the system language." => "默认跟随系统语言。",
        "Default keeps the stock look; Crisp and Max look sharper." => {
            "默认保留原貌，清晰和最高档会增强细节。"
        }
        "Depth of field" => "景深",
        "Desired frame rate" => "目标帧率",
        "Detail of fog, haze and light shafts." => "控制雾霭和光束的细节。",
        "Detail of reflections on glass, cars and water." => "调整玻璃、车身和水面反射的细节。",
        "Detail of water surfaces and waves." => "调整水面和波浪的细节。",
        "Detailed" => "详细",
        "Disable tearing" => "防止画面撕裂",
        "Disables frame generation." => "关闭帧生成。",
        "Display" => "显示",
        "Display & HDR" => "显示与 HDR",
        "DLSS 5 Intensity" => "DLSS 5 效果强度",
        "DLSS 5 Model Build" | "DLSS 5 model build" => "DLSS 5 模型精度",
        "DLSS 5 Neural Rendering" => "DLSS 5 神经渲染",
        "DLSS 5 Neural Rendering (Exp.)" => "DLSS 5 神经渲染（实验）",
        "DLSS 5 NR intensity" => "DLSS 5 效果强度",
        "DLSS 5 NR skin" => "DLSS 5 皮肤",
        "DLSS 5 NR structure" => "DLSS 5 结构",
        "DLSS 5 NR tone" => "DLSS 5 色调",
        "DLSS 5 Skin" => "DLSS 5 皮肤",
        "DLSS 5 Structure" => "DLSS 5 结构",
        "DLSS 5 Tone" => "DLSS 5 色调",
        "DLSS frame generation requires Reflex" => "DLSS 插帧需要开启 Reflex。",
        "DLSS model preset" => "DLSS 模型",
        "DLSS Neural Rendering" => "DLSS 神经渲染",
        "DLSS only" => "仅限 DLSS",
        "DLSS Preset" => "DLSS 模型",
        "Draws fewer pixels, then rebuilds a sharp full-size image." => {
            "先降低内部渲染分辨率，再重建清晰的全尺寸画面。"
        }
        "DualSense Adaptive Triggers" | "DualSense adaptive triggers" => "DualSense 自适应扳机",
        "DualSense Haptics" | "DualSense haptics" => "DualSense 触觉反馈",
        "DualSense Haptics Gain" | "DualSense haptics gain" => "DualSense 触觉反馈增益",
        "DualSense Lightbar" | "DualSense lightbar" => "DualSense 灯条",
        "DualSense map gestures" => "DualSense 地图手势",
        "DualSense pads only. Auto disables it for Xbox controllers." => {
            "自动模式下，使用 Xbox 手柄时会关闭此功能。"
        }
        "DualSense Police Radio" | "DualSense police radio" => "DualSense 警用电台",
        "DualSense PS5 feel" => "DualSense 的 PS5 手感",
        "DualSense Speaker" | "DualSense speaker" => "DualSense 扬声器",
        "DualSense Speaker Gain" | "DualSense speaker gain" => "DualSense 扬声器增益",
        "DualSense touchpad map" => "DualSense 触摸板地图操作",
        "DualSense Trigger Rumble" | "DualSense trigger rumble" => "DualSense 扳机振动",
        "DualSense Trigger Strength" | "DualSense trigger strength" => "DualSense 扳机强度",
        "Dusk Settings" => "LMB 画面设置",
        "en" => "英语",
        "Enable hardware-accelerated GPU scheduling (HAGS) or turn off frame generation" => {
            "请开启硬件加速 GPU 调度（HAGS），或关闭插帧。"
        }
        "Enables PC mouse and keyboard input alongside controllers." => {
            "使用手柄的同时也能用键盘和鼠标。"
        }
        "Enables scene depth-of-field blur." => "模拟景物失焦时的模糊。",
        "Enables screen-edge darkening." => "使画面边缘变暗。",
        "Enables the heat distortion effect." => "模拟高温造成的空气扭曲。",
        "Engine field 0x494; Game default leaves it." => "引擎参数 0x494，选择游戏默认可保留原值。",
        "Engine field 0x49c; Game default leaves it." => "引擎参数 0x49c，选择游戏默认可保留原值。",
        "Engine field 0x4a8; Game default leaves it." => "引擎参数 0x4a8，选择游戏默认可保留原值。",
        "Engine field 0x4ac; Game default leaves it." => "引擎参数 0x4ac，选择游戏默认可保留原值。",
        "Engine field 0x4b4; Game default leaves it." => "引擎参数 0x4b4，选择游戏默认可保留原值。",
        "Engine field 0x4bc; Game default leaves it." => "引擎参数 0x4bc，选择游戏默认可保留原值。",
        "Engine field 0x4c0; Game default leaves it." => "引擎参数 0x4c0，选择游戏默认可保留原值。",
        "Engine field 0x4c8; Game default leaves it." => "引擎参数 0x4c8，选择游戏默认可保留原值。",
        "Engine field 0x4d0; Game default leaves it." => "引擎参数 0x4d0，选择游戏默认可保留原值。",
        "Engine field 0x4d4; Game default leaves it." => "引擎参数 0x4d4，选择游戏默认可保留原值。",
        "Engine field 0x4f0; Game default leaves it." => "引擎参数 0x4f0，选择游戏默认可保留原值。",
        "Engine field 0x4f4; Game default leaves it." => "引擎参数 0x4f4，选择游戏默认可保留原值。",
        "Engine field 0x4f8; Game default leaves it." => "引擎参数 0x4f8，选择游戏默认可保留原值。",
        "Engine field 0x4fc; Game default leaves it." => "引擎参数 0x4fc，选择游戏默认可保留原值。",
        "Engine field 0x500; Game default leaves it." => "引擎参数 0x500，选择游戏默认可保留原值。",
        "Engine field 0x504; Game default leaves it." => "引擎参数 0x504，选择游戏默认可保留原值。",
        "Engine field 0x508; Game default leaves it." => "引擎参数 0x508，选择游戏默认可保留原值。",
        "Engine field 0x50c; Game default leaves it." => "引擎参数 0x50c，选择游戏默认可保留原值。",
        "Engine field 0x514; Game default leaves it." => "引擎参数 0x514，选择游戏默认可保留原值。",
        "Engine field 0x518; Game default leaves it." => "引擎参数 0x518，选择游戏默认可保留原值。",
        "Engine field 0x51c; Game default leaves it." => "引擎参数 0x51c，选择游戏默认可保留原值。",
        "Engine field 0x520; Game default leaves it." => "引擎参数 0x520，选择游戏默认可保留原值。",
        "Engine field 0x528; Game default leaves it." => "引擎参数 0x528，选择游戏默认可保留原值。",
        "Engine field 0x52c; Game default leaves it." => "引擎参数 0x52c，选择游戏默认可保留原值。",
        "Engine field 0x530; Game default leaves it." => "引擎参数 0x530，选择游戏默认可保留原值。",
        "Engine field 0x534; Game default leaves it." => "引擎参数 0x534，选择游戏默认可保留原值。",
        "Engine field 0x538; Game default leaves it." => "引擎参数 0x538，选择游戏默认可保留原值。",
        "Engine field 0x53c; Game default leaves it." => "引擎参数 0x53c，选择游戏默认可保留原值。",
        "Engine field 0x540; Game default leaves it." => "引擎参数 0x540，选择游戏默认可保留原值。",
        "Engine field 0x544; Game default leaves it." => "引擎参数 0x544，选择游戏默认可保留原值。",
        "Engine field 0x548; Game default leaves it." => "引擎参数 0x548，选择游戏默认可保留原值。",
        "Engine field 0x54c; Game default leaves it." => "引擎参数 0x54c，选择游戏默认可保留原值。",
        "Engine field 0x550; Game default leaves it." => "引擎参数 0x550，选择游戏默认可保留原值。",
        "Engine field 0x554; Game default leaves it." => "引擎参数 0x554，选择游戏默认可保留原值。",
        "Engine field 0x558; Game default leaves it." => "引擎参数 0x558，选择游戏默认可保留原值。",
        "Engine field 0x55c; Game default leaves it." => "引擎参数 0x55c，选择游戏默认可保留原值。",
        "Engine field 0x560; Game default leaves it." => "引擎参数 0x560，选择游戏默认可保留原值。",
        "Engine field 0x564; Game default leaves it." => "引擎参数 0x564，选择游戏默认可保留原值。",
        "Engine field 0x568; Game default leaves it." => "引擎参数 0x568，选择游戏默认可保留原值。",
        "Engine field 0x578; Game default leaves it." => "引擎参数 0x578，选择游戏默认可保留原值。",
        "Engine field 0x57c; Game default leaves it." => "引擎参数 0x57c，选择游戏默认可保留原值。",
        "Engine field 0x580; Game default leaves it." => "引擎参数 0x580，选择游戏默认可保留原值。",
        "Engine field 0x584; Game default leaves it." => "引擎参数 0x584，选择游戏默认可保留原值。",
        "Engine field 0x588; Game default leaves it." => "引擎参数 0x588，选择游戏默认可保留原值。",
        "Engine field 0x58c; Game default leaves it." => "引擎参数 0x58c，选择游戏默认可保留原值。",
        "Engine field 0x590; Game default leaves it." => "引擎参数 0x590，选择游戏默认可保留原值。",
        "Engine field 0x591; Game default leaves it." => "引擎参数 0x591，选择游戏默认可保留原值。",
        "Engine field 0x59c; Game default leaves it." => "引擎参数 0x59c，选择游戏默认可保留原值。",
        "Engine field 0x5a0; Game default leaves it." => "引擎参数 0x5a0，选择游戏默认可保留原值。",
        "Engine field 0x5a4; Game default leaves it." => "引擎参数 0x5a4，选择游戏默认可保留原值。",
        "Engine field 0x5a8; Game default leaves it." => "引擎参数 0x5a8，选择游戏默认可保留原值。",
        "Engine field 0x5a9; Game default leaves it." => "引擎参数 0x5a9，选择游戏默认可保留原值。",
        "Engine field 0x5b4; Game default leaves it." => "引擎参数 0x5b4，选择游戏默认可保留原值。",
        "Engine field 0x5b8; Game default leaves it." => "引擎参数 0x5b8，选择游戏默认可保留原值。",
        "Engine field 0x5c4; Game default leaves it." => "引擎参数 0x5c4，选择游戏默认可保留原值。",
        "Engine field 0x5c8; Game default leaves it." => "引擎参数 0x5c8，选择游戏默认可保留原值。",
        "Engine field 0x5d0; Game default leaves it." => "引擎参数 0x5d0，选择游戏默认可保留原值。",
        "Engine field 0x5d4; Game default leaves it." => "引擎参数 0x5d4，选择游戏默认可保留原值。",
        "Engine field 0x5d8; Game default leaves it." => "引擎参数 0x5d8，选择游戏默认可保留原值。",
        "Engine field 0x5dc; Game default leaves it." => "引擎参数 0x5dc，选择游戏默认可保留原值。",
        "Engine field 0x5e0; Game default leaves it." => "引擎参数 0x5e0，选择游戏默认可保留原值。",
        "Engine field 0x5e4; Game default leaves it." => "引擎参数 0x5e4，选择游戏默认可保留原值。",
        "Engine field 0x5e8; Game default leaves it." => "引擎参数 0x5e8，选择游戏默认可保留原值。",
        "Engine field 0x5ec; Game default leaves it." => "引擎参数 0x5ec，选择游戏默认可保留原值。",
        "Engine field 0x5f0; Game default leaves it." => "引擎参数 0x5f0，选择游戏默认可保留原值。",
        "Engine field 0x5f4; Game default leaves it." => "引擎参数 0x5f4，选择游戏默认可保留原值。",
        "Engine field 0x5f8; Game default leaves it." => "引擎参数 0x5f8，选择游戏默认可保留原值。",
        "Engine field 0x604; Game default leaves it." => "引擎参数 0x604，选择游戏默认可保留原值。",
        "Engine field 0x608; Game default leaves it." => "引擎参数 0x608，选择游戏默认可保留原值。",
        "Engine field 0x60c; Game default leaves it." => "引擎参数 0x60c，选择游戏默认可保留原值。",
        "Engine field 0x610; Game default leaves it." => "引擎参数 0x610，选择游戏默认可保留原值。",
        "Engine field 0x614; Game default leaves it." => "引擎参数 0x614，选择游戏默认可保留原值。",
        "Engine field 0x618; Game default leaves it." => "引擎参数 0x618，选择游戏默认可保留原值。",
        "Engine field 0x619; Game default leaves it." => "引擎参数 0x619，选择游戏默认可保留原值。",
        "Engine field 0x61c; Game default leaves it." => "引擎参数 0x61c，选择游戏默认可保留原值。",
        "Engine field 0x620; Game default leaves it." => "引擎参数 0x620，选择游戏默认可保留原值。",
        "English" => "英语",
        "English (US)" => "英语（美国）",
        "es" => "西班牙语",
        "Exit Game" | "exit game" => "退出游戏",
        "Exit to Desktop? Press Enter/A again to confirm" => {
            "确定退出到桌面？再次按 Enter 或 A 确认。"
        }
        "Experimental" => "实验选项",
        "Experimental: base horizontal first-person view at 16:9." => {
            "调整 16∶9 画面下第一人称的基础水平视角。"
        }
        "Experimental: relights upscaled frames with NVIDIA DLSS 5." => {
            "通过 NVIDIA DLSS 5 重新计算超分画面的光照。"
        }
        "Experimental: warps the view with late input before display." => {
            "显示前根据最新输入调整视角。"
        }
        "Export Preset" => "导出预设",
        "exposure" => "曝光",
        "Exposure (EV)" => "曝光补偿（EV）",
        "Feeds the raw reflection signal into DLSS Ray Reconstruction." => {
            "将未经降噪的反射信号直接交给 DLSS 光线重建。"
        }
        "FG" => "插帧",
        "FG Camera Mode" | "FG camera mode" => "插帧镜头模式",
        "FG off" => "插帧关闭",
        "Fine-tunes how ray-traced lighting is cleaned up each frame." => {
            "调整每一帧光追照明的降噪方式。"
        }
        "First person" => "第一人称视角",
        "First-person FOV (Experimental)" => "第一人称视野（实验）",
        "First-Person Shortcut" | "First-person shortcut" => "第一人称快捷键",
        "First-person view" => "第一人称视角",
        "Fixed" => "固定刷新率",
        "Fixes seasonal weather while keeping story weather." => {
            "修复季节天气变化，保留剧情指定的天气。"
        }
        "Flips the scroll direction for weapon and radio wheels." => {
            "调换武器轮盘和电台轮盘的滚动方向。"
        }
        "Forced MFG needs a compatible unlocker DLL in bin/mfg and Frame Warp off. Use 2x" => {
            "缺少多帧生成兼容组件或已开帧扭曲，请改用 2×。"
        }
        "FP8 is faster on cards that support it." => "在支持 FP8 的显卡上，FP8 运行更快。",
        "FPS" => "帧率",
        "fps cap" => "帧率上限",
        "FPS Monitor Style" | "FPS monitor style" => "帧率面板样式",
        "fr" => "法语",
        "Frame cap while the game window is in the background." => "游戏窗口在后台时的帧率上限。",
        "Frame Generation" | "Frame generation" => "帧生成",
        "Frame Generation Backend" | "Frame generation backend" => "插帧后端",
        "Frame generation backend is off. Select a backend or turn off the multiplier" => {
            "尚未选择插帧后端，请选择后端或关闭插帧。"
        }
        "Frame generation multiplier" => "插帧倍率",
        "Frame generation off" => "插帧关闭",
        "Frame generation requires an active upscaler (use DLSS + DLAA, FSR, or XeSS for native resolution)" => {
            "插帧需开启超分。原生分辨率可选 DLAA、FSR 或 XeSS。"
        }
        "Frame Pacing" | "Frame pacing" => "帧间隔控制",
        "Frame rate cap" => "帧率上限",
        "Frame Rate Limit" => "帧率上限",
        "Frame Warp" => "帧扭曲",
        "Frame Warp requires an NVIDIA RTX GPU. Set latency mode to Off on this GPU" => {
            "帧扭曲需要 RTX 显卡，请关闭低延迟模式。"
        }
        "Frame Warp with Frame Gen" => "插帧时启用帧扭曲",
        "Free-roam rain fix" => "自由探索降雨修复",
        "Full" => "完整",
        "Full keeps the highest texture detail." => "完整档保留最高纹理细节。",
        "Fullscreen" => "全屏",
        "Fully takes effect the next time the game starts." => "下次启动游戏时完全生效。",
        "Fur display quality" => "毛皮显示质量",
        "Game" => "游戏原版",
        "Game default" => "游戏默认",
        "Gamma" => "伽马",
        "Global illumination quality" => "全局光照质量",
        "Gold" => "黄金",
        "Graphics" => "画面",
        "Graphics Memory Budget" => "显存预算",
        "Graphics Preset" | "Graphics preset" => "画质预设",
        "Graphics quality preset" => "画质方案",
        "Graphics: " => "画面设置  ",
        "Grass detail distance" => "草地细节距离",
        "Grass shadows" => "草地阴影",
        "Hair memory budget" => "头发显存预算",
        "Hair simulation quality" => "头发模拟质量",
        "Hair Tile Shadows" | "Hair tile shadows" => "发丝分区阴影",
        "HDR Black Floor" => "HDR 黑位",
        "HDR Blowout Restoration" => "HDR 高光颜色恢复",
        "HDR Brightness" | "HDR brightness" => "HDR 亮度",
        "HDR Contrast" => "HDR 对比度",
        "HDR Dither" => "HDR 抖动降色带",
        "HDR Exposure" => "HDR 曝光",
        "HDR Gamma Correction" => "HDR 伽马校正",
        "HDR Grade Hue Correction" => "HDR 调色色相校正",
        "HDR Grade Strength" => "HDR 调色强度",
        "HDR Grade Upgrade (RenoDX)" => "HDR 调色增强（RenoDX）",
        "HDR Highlight Blowout" => "HDR 高光泛白",
        "HDR Highlight Saturation" => "HDR 高光饱和度",
        "HDR Highlights" => "HDR 高光",
        "HDR Hue Correction" => "HDR 色相校正",
        "HDR Hue Processor" => "HDR 色相处理",
        "HDR Output" | "HDR output" => "HDR 输出",
        "HDR Paper White" | "HDR paper white" => "HDR 纸白亮度",
        "HDR Peak Brightness" | "HDR peak brightness" => "HDR 峰值亮度",
        "HDR Per-Channel Tone Mapping" => "HDR 分通道色调映射",
        "HDR Saturation" => "HDR 饱和度",
        "HDR Saturation Correction" => "HDR 饱和度校正",
        "HDR Shadows" => "HDR 阴影",
        "HDR Tone Mapping" | "HDR tone mapping" => "HDR 色调映射",
        "HDR Vignette" => "HDR 暗角",
        "HDR White Clip" => "HDR 白场裁剪",
        "Heat haze" => "热浪扭曲",
        "Heatwave" => "热浪扭曲",
        "Height-map shadow quality" => "高度图阴影质量",
        "Hidden" => "隐藏",
        "Hide" => "隐藏",
        "High" => "高",
        "High-detail vehicles" => "高精度载具数量",
        "High-End PC" => "高配电脑",
        "high-end-pc" => "高配电脑",
        "Higher values pick sharper texture levels sooner." => "数值越高，越早显示更清晰的纹理。",
        "How far below your screen's resolution the game is drawn." => {
            "控制内部渲染分辨率与输出分辨率的比例。"
        }
        "How far out the game keeps full scenery detail." => "设置远处场景保留完整细节的范围。",
        "How far the camera turns for each inch of mouse travel." => {
            "设置鼠标每移动一英寸时镜头的转动幅度。"
        }
        "How HDR highlights are mapped to your display." => "决定屏幕如何呈现 HDR 高光。",
        "How much DLSS 5 changes skin rendering." => "控制 DLSS 5 改变皮肤质感的程度。",
        "How much DLSS 5 reshapes surface detail." => "调节 DLSS 5 改变表面结构细节的程度。",
        "How much DLSS 5 shifts colour and contrast." => "调整 DLSS 5 对颜色和对比度的影响。",
        "How sharp the picture is while Ray Reconstruction runs." => {
            "调整启用光线重建时的画面清晰度。"
        }
        "HUD and UI resolution" => "界面分辨率",
        "HUD corner" => "性能面板位置",
        "HUD hardware specs" => "显示硬件信息",
        "HUD Placement" => "界面位置",
        "HUD Scale" => "界面缩放",
        "HUD System Specs" => "显示硬件信息",
        "Imposter quality" => "远景替代模型质量",
        "Improves the quality of ray-traced indirect light." => "改善光线追踪间接照明的质量。",
        "Install libxess_fg.dll in bin/xess or turn off frame generation" => {
            "请将 libxess_fg.dll 放到 bin/xess，或关闭插帧。"
        }
        "Install the DLSS-G DLL (nvngx_dlssg.dll) or turn off frame generation" => {
            "缺少 nvngx_dlssg.dll。请安装 DLSS 插帧组件或关闭插帧。"
        }
        "Install the FP16 model in bin/dlssnr/fp16" => "请将 FP16 模型放到 bin/dlssnr/fp16。",
        "Install the FP8 model in bin/dlssnr/fp8 or select an installed build" => {
            "缺少 FP8 模型，请安装或切换至已有的模型。"
        }
        "Install the model in bin/dlssnr/fp8 or bin/dlssnr/fp16" => {
            "模型应安装在 bin/dlssnr/fp8 或 fp16 目录。"
        }
        "Install the Streamline DLLs in bin/streamline or turn off frame generation" => {
            "请将 Streamline 组件放入 bin/streamline，或关闭插帧。"
        }
        "Invert Mouse Wheel" => "反转鼠标滚轮",
        "Invert Mouse Y" => "反转鼠标纵轴",
        "It hides itself after a few seconds." => "提示会在几秒后自动消失。",
        "Keep playing or " => "可继续游戏，也可选择 ",
        "Keep playing or Restart later" => "可继续游戏，稍后重启。",
        "Keeps Frame Warp on when frame generation is on." => "启用帧生成时仍然使用帧扭曲。",
        "Keeps textures sharp at steep viewing angles." => "从倾斜角度观察时保持纹理清晰。",
        "Keeps wakes and splashes drawn in the right order." => "按正确顺序绘制尾流与水花。",
        "Keyboard" => "键盘",
        "Keyboard & mouse" => "键盘与鼠标",
        "Keyboard & Mouse Preset" => "键鼠布局预设",
        "Keyboard and mouse" => "键盘与鼠标",
        "Keyboard and mouse preset" => "键鼠布局预设",
        "Keyboard Driving" | "Keyboard driving" => "键盘驾驶",
        "Labs" => "实验室",
        "Language" => "显示语言",
        "language" => "语言",
        "Latency" => "延迟",
        "Latency mode" => "低延迟模式",
        "Legacy RT reflection denoiser bypass." => "旧版功能，可跳过光追反射的降噪。",
        "Lens flare resolution shift" => "镜头光晕降采样",
        "Lets a pad and mouse and keyboard play at the same time." => {
            "允许同时使用手柄和键鼠操作。"
        }
        "Lets multi frame generation run on more cards." => "让更多显卡能够使用多帧生成。",
        "Level of Detail Scale" => "细节距离倍率",
        "Light through thin surfaces" => "薄层透光",
        "Lighting quality" => "场景照明质量",
        "Lights the controller bar to match the game." => "让手柄灯条随游戏状态变化。",
        "Lists every field of the game's settings block." => "显示游戏画质设置中的所有底层参数。",
        "Live" => "立即生效",
        "Live · NGX" => "生效中 · NGX",
        "Live · Streamline" => "生效中 · Streamline",
        "LMB SETTINGS" => "LMB 设置",
        "LOADING PIPELINES" => "正在加载管线",
        "Loads a whole template; any edit makes it Custom." => {
            "载入整套画质参数。修改任一项后切换为自定义。"
        }
        "Local Shadow Quality" | "Local shadow quality" => "局部阴影质量",
        "Locked" => "未解锁",
        "Locked by benchmark" => "基准测试已锁定",
        "Locked by launch flag" => "已由启动器指定",
        "Long shadows" => "长阴影",
        "Longest blur streak the game draws." => "限制运动拖影的最大长度。",
        "Low" => "低",
        "Low Spec 8 GB" => "低配电脑 8 GB",
        "low-end" => "入门级电脑",
        "low-spec" => "低配电脑",
        "Lower detail frees video memory and steadies the frame rate." => {
            "降低细节可减少显存占用并稳定帧率。"
        }
        "Makes the upscaled picture look crisper." => "增强超分画面的细节。",
        "Manual" => "手动",
        "Map multisampling" => "地图多重采样",
        "Match monitor" => "跟随显示器",
        "Match monitor uses the launcher display size." => {
            "跟随显示器时使用启动器检测到的屏幕尺寸。"
        }
        "Match your display so highlights neither clip nor look dull." => {
            "请匹配显示器峰值，避免高光过曝或发灰。"
        }
        "Max" => "最高",
        "May change focus effects in cutscenes and gameplay." => "会影响过场和游玩时的对焦效果。",
        "Medium" => "中",
        "Memory kept for streaming the world as you move." => "为移动时动态载入场景预留的内存。",
        "Memory mode" => "内存模式",
        "MFG Unlocker" => "多帧生成兼容组件",
        "Mirror quality" => "镜面反射质量",
        "Mixed Input" | "Mixed input" => "混合输入",
        "Modern" => "现代",
        "Monitor" => "显示器",
        "Motion Blur" | "Motion blur" => "动态模糊",
        "Motion Blur Limit" | "Motion blur limit" => "动态模糊长度上限",
        "Motion Blur Strength" | "Motion blur strength" => "动态模糊强度",
        "Mouse & Keyboard" => "键盘与鼠标",
        "Mouse Sensitivity" => "鼠标灵敏度",
        "Moves the radar to the edges of an ultrawide screen." => "在超宽屏上将雷达移到屏幕边缘。",
        "Moving the mouse forward looks down instead of up." => "向前移动鼠标时视角向下。",
        "Multi Frame Gen Unlocker" => "多帧生成兼容组件",
        "MYTHIC" | "Mythic" => "神话",
        "N/A" => "不可用",
        "Native" => "原生",
        "Native (DLAA)" => "原生（DLAA）",
        "Needs DLSS as the upscaler." => "需先将超分引擎设为 DLSS。",
        "Needs DLSS or RR and a supported driver; falls back if absent." => {
            "需开启 DLSS 或光线重建，驱动不支持时自动回退。"
        }
        "Needs DLSS RR" => "需光线重建",
        "Needs Resizable BAR. Restart to apply." => "需要开启 Resizable BAR，重启游戏后生效。",
        "Needs RTX 40 or 50. Restart to apply." => "需 RTX 40 或 50 系列显卡，重启后生效。",
        "Needs RTX and the Streamline files. Restart to apply." => {
            "需 RTX 显卡和 Streamline 组件，重启后生效。"
        }
        "Needs upscaler" => "需开启超分",
        "No achievements recorded for this title." => "本游戏暂无成就记录。",
        "No achievements unlocked yet." => "尚未解锁任何成就。",
        "No cap" => "不限制",
        "No results" => "没有匹配的选项",
        "No Tearing" => "防止画面撕裂",
        "none" => "无",
        "NVAPI CPU-Visible VRAM (CVV)" => "CPU 可见显存（NVAPI CVV）",
        "Object detail distance" => "物件细节距离",
        "Off" | "off" => "关",
        "Off keeps the game's own scaler; DLSS suits NVIDIA." => {
            "关闭后沿用游戏缩放方式。NVIDIA 显卡可选 DLSS。"
        }
        "Off keeps the game's own view. Game build 1.0.2.1 only." => {
            "关闭时沿用游戏视角。仅适用游戏 1.0.2.1。"
        }
        "Off uses the engine's normal budget." => "关闭时使用引擎默认预算。",
        "Off: Start and Select act instantly; F10 opens this menu." => {
            "关闭时 Start 和 Select 立即响应，F10 打开菜单。"
        }
        "On" | "on" => "开",
        "On + Boost" => "开启并增强",
        "On: Start+Select also opens it, with a short wait on each press." => {
            "开启后也能同时按下两键打开菜单，单按会稍有延迟。"
        }
        "Other add-on IDs" => "其他附加内容编号",
        "Overall strength of DLSS 5 neural rendering." => "控制 DLSS 5 神经渲染的整体强度。",
        "Overlay" => "叠加面板",
        "Overlay & HUD" => "叠加面板与界面",
        "Overlay Corner" => "性能面板位置",
        "Overridden by [overrides]" => "由配置文件的 overrides 项控制",
        "Parallax occlusion quality" => "视差遮蔽质量",
        "Particle lighting quality" => "粒子照明质量",
        "Particle quality" => "粒子质量",
        "Particle shadows" => "粒子阴影",
        "People props texture limit" => "角色配件纹理上限",
        "People texture limit" => "角色纹理上限",
        "Perf HUD: " => "性能面板  ",
        "Performance" => "性能",
        "Performance gives the most frames; Native keeps every pixel." => {
            "性能档偏重帧率，原生档保留全部像素。"
        }
        "Performance HUD" => "性能面板",
        "Performance Overlay" => "性能面板",
        "Picks which NVIDIA image model cleans up the picture." => {
            "选择 NVIDIA 用于重建画面的模型。"
        }
        "pl" => "波兰语",
        "Plays game audio through the DualSense haptic motors." => {
            "将游戏音频转换为 DualSense 手柄振动。"
        }
        "Plays game sounds from the controller speaker." => "用手柄扬声器播放游戏音效。",
        "Plays police scanner chatter on the controller." => "通过手柄播放警用电台通话。",
        "POSITION" => "位置",
        "Preset J" => "预设 J",
        "Preset K" => "预设 K",
        "Preset L" => "预设 L",
        "Preset M" => "预设 M",
        "Press F9 to cycle it at any time." => "随时按 F9 循环切换显示模式。",
        "PREVIEW" => "预览",
        "Projection (Default)" => "投影（默认）",
        "Projection avoids pan ghosting; Synced (GPU) uses" => "投影模式减轻平移拖影。GPU 同步模式",
        "pt-BR" => "巴西葡萄牙语",
        "Quality" => "质量",
        "Rain fix" => "降雨修复",
        "Raises the darkest black level in the HDR scene." => "调高 HDR 场景中最暗区域的亮度下限。",
        "RAM" => "内存",
        "Raw" => "原始",
        "Raw Engine Tweaks" => "底层引擎选项",
        "Ray Reconstruction" => "光线重建",
        "Ray Reconstruction Mode" => "光线重建档位",
        "Ray Reconstruction Preset" => "光线重建模型",
        "Ray Reconstruction quality" => "光线重建质量",
        "Ray Tracing Quality" => "光线追踪质量",
        "Ray tracing quality" => "光追质量",
        "Ray-traced distant lights" => "远处光源光追阴影",
        "Ray-traced local shadows" => "局部光追阴影",
        "Ray-traced moving shadows" => "动态物体光追阴影",
        "Ray-traced sun shadows" => "太阳光追阴影",
        "Ray-tracing structure quality" => "光追结构质量",
        "Real (CPU)" => "实时（CPU）",
        "Real uses legacy CPU camera." => "实时模式使用原来的 CPU 镜头数据。",
        "Reduce Motion" | "Reduce motion" => "减少动画",
        "Reduces hue shifts from the game's color grade." => "减轻游戏调色造成的色相偏移。",
        "Reflection Quality" | "Reflection quality" => "反射质量",
        "Reflex 2 Frame Warp (Exp.)" => "Reflex 2 帧扭曲（实验）",
        "Reflex requires an NVIDIA GPU. Set latency mode to Off" => {
            "Reflex 需要 NVIDIA 显卡，请关闭低延迟模式。"
        }
        "Refreshes the game waits for between frames." => "两帧之间等待的屏幕刷新次数。",
        "render-frame matrices to reduce character warble;" => "使用渲染帧的矩阵，减轻角色晃动。",
        "Requires DLSS Ray Reconstruction and a restart." => "需开启 DLSS 光线重建并重启游戏。",
        "Resets frame" => "重置历史帧",
        "Resistance of the adaptive triggers." => "调整自适应扳机的阻力。",
        "Resolution" => "输出分辨率",
        "Resolution of shadows cast by the sun and moon." => "调整太阳和月亮投射的阴影分辨率。",
        "Resolution of shadows from lamps and headlights." => "调整灯具与车灯投射的阴影分辨率。",
        "Restart" => "需重启",
        "Restart later" => "稍后重启",
        "Restart needed" => "重启后生效",
        "Restart required" => "需要重启",
        "Restart to apply." => "重启后应用。",
        "Restores color in bright areas during tone mapping." => "在色调映射过程中找回亮部的色彩。",
        "Restores falling free-roam rain outside missions." => "在任务之外恢复可见的降雨效果。",
        "RR Ray Tracing Blend" | "RR ray tracing blend" => "光线重建混合",
        "RT" => "光追",
        "RTX 20/30/40 requires FP16" => "RTX 20、30、40 系列需要 FP16。",
        "ru" => "俄语",
        "Runs NVIDIA DLSS frame generation directly, up to 2×." => {
            "直接调用 NVIDIA DLSS 插帧，最高 2×。"
        }
        "Save Bug Bundle (Ctrl+F12)" => "保存诊断包（Ctrl+F12）",
        "Saved 1" => "存档 1",
        "Saved 2" => "存档 2",
        "Saved 3" => "存档 3",
        "Saved 4" => "存档 4",
        "Saved to controls.ini and applied live." => "保存到 controls.ini 并立即应用。",
        "Saved — applies at the next frame reset" => "已保存，下次重置帧历史时生效。",
        "Saved — restart the game to start Streamline Frame Generation" => {
            "已保存，重启游戏后开启 Streamline 插帧。"
        }
        "Saved — restart to apply" => "已保存，重启游戏后生效。",
        "Scales HDR brightness below the peak." => "调整峰值以下的 HDR 画面亮度。",
        "Scales how soon distant models switch detail." => "调整远处模型切换细节等级的距离。",
        "Scales motion blur shutter length when Motion Blur is on." => {
            "启用动态模糊后，按比例调整模拟快门时长。"
        }
        "screen edges" => "屏幕边缘",
        "Screen vignette" => "暗角",
        "Screen-space samples" => "屏幕空间采样数",
        "Seasonal weather fix" => "季节天气修复",
        "Secret Achievement" => "隐藏成就",
        "SECRETS" => "隐藏成就",
        "See-through shadow quality" => "半透明阴影质量",
        "Select a different backend. Native NGX frame generation requires RTX 40 or 50" => {
            "原生 NGX 插帧需要 RTX 40 或 50 系列显卡。"
        }
        "Select a frame generator supported by your GPU. This backend requires an NVIDIA RTX GPU" => {
            "该后端需 NVIDIA RTX 显卡，请更换插帧引擎。"
        }
        "Select an HDR-capable display or turn off HDR" => {
            "显示器不支持 HDR，请切换显示器或关闭 HDR。"
        }
        "Select DLSS upscaling or turn off Ray Reconstruction" => {
            "请选择 DLSS 超分，或关闭光线重建。"
        }
        "Select DLSS upscaling to enable DLSS 5 NR" => "需先启用 DLSS 超分才能使用神经渲染。",
        "Select FSR or XeSS. DLSS requires an NVIDIA RTX GPU" => {
            "DLSS 需要 NVIDIA RTX 显卡。请改用 FSR 或 XeSS。"
        }
        "Selects the keyboard and mouse layout." => "选择键盘和鼠标的操作布局。",
        "Self-shadowing on character hair." => "控制角色头发的自阴影效果。",
        "Set the frame generation multiplier to Off or allow Frame Warp with FG" => {
            "请关闭插帧，或允许插帧时使用帧扭曲。"
        }
        "Sets the language for the menu and performance HUD." => "设置菜单与性能面板的显示语言。",
        "Sets the title display size at startup." => "设置游戏启动时的输出分辨率。",
        "Sets where the FPS monitor sits on screen." => "选择性能面板在屏幕上的位置。",
        "Shader Compile Toast" => "着色器编译提示",
        "Shader notification" => "着色器提示",
        "Shader prewarm" => "着色器预热",
        "Shader replacements" => "着色器替换",
        "Sharpening" => "超分锐化",
        "Sharpening Mode" | "Sharpening mode" => "锐化滤镜",
        "Sharpening strength (adv.)" => "锐化强度（高级）",
        "Show" => "显示",
        "Shown" => "显示",
        "Shows a short reminder of the menu keys when the game starts." => {
            "游戏启动时短暂显示菜单快捷键。"
        }
        "Shows CPU and GPU names in the expanded HUD." => "在详细性能面板中显示 CPU 和 GPU 型号。",
        "Shows frame rate and frame time on screen while you play." => "游戏中显示帧率和帧时间。",
        "Shows the compiling-shaders status during gameplay." => "游玩时显示正在编译着色器的提示。",
        "Silver" => "白银",
        "Simple" => "基础",
        "Simple / Advanced" => "基础/高级",
        "Skodar runs DLSS frame generation through NVIDIA Streamline." => {
            "Skodar 通过 NVIDIA Streamline 实现 DLSS 插帧。"
        }
        "Small object cull size" => "小型物件剔除阈值",
        "Soft Shadows" | "Soft shadows" => "柔和阴影",
        "Softness of shadow edges; Default keeps the title's." => {
            "调整阴影边缘的柔和程度。默认使用游戏原值。"
        }
        "SOUND" => "提示音",
        "Square / X + D-Pad Down" => "方块或 X 键 ＋ 方向键下",
        "Startup movies" => "开场动画",
        "Startup shortcut hint" => "启动快捷键提示",
        "Steam Right Grip" => "Steam 右握把",
        "Stock" => "原版",
        "Streaming Budget" => "流送预算",
        "Streamline on RTX 20/30 requires the external MFG Unlocker in bin/mfg, enabled with Frame Warp off" => {
            "RTX 20/30 的 Streamline 多帧生成需要兼容组件并关闭帧扭曲。"
        }
        "Strength of DualSense haptic feedback." => "调整 DualSense 的触觉反馈强度。",
        "Subsurface scattering" => "次表面散射",
        "Sun screen-space shadows" => "太阳屏幕空间阴影",
        "Sun Shadow Quality" | "Sun shadow quality" => "太阳阴影质量",
        "Swipe to pan and pinch to zoom on the map." => "在触摸板上滑动平移地图，双指捏合缩放。",
        "Switches between first and third person on a controller." => {
            "用手柄切换第一和第三人称视角。"
        }
        "Switches the title camera. F7 also toggles it." => "切换游戏镜头，也可按 F7。",
        "Sync Interval" | "Sync interval" => "垂直同步间隔",
        "Synced (GPU)" => "同步（GPU）",
        "Synchronizes presentation to display refresh." => "让画面呈现与屏幕刷新同步。",
        "Tabs" => "换页",
        "Takes effect the next time the game starts." => "下次启动游戏时生效。",
        "Tells the game how bright your screen can get." => "告知游戏显示器能达到的最高亮度。",
        "Temporal Anti-Aliasing" => "时间抗锯齿（TAA）",
        "Temporal anti-aliasing" => "时间抗锯齿",
        "Tessellation" => "曲面细分",
        "Test Toast" => "测试通知",
        "Texture Detail" | "Texture detail" => "纹理细节",
        "Texture distance, all" => "全局纹理距离",
        "Texture distance, buildings" => "建筑纹理距离",
        "Texture distance, distant" => "远景纹理距离",
        "Texture distance, far 1" => "一级远景纹理距离",
        "Texture distance, far 2" => "二级远景纹理距离",
        "Texture distance, far 3" => "三级远景纹理距离",
        "Texture distance, far 4" => "四级远景纹理距离",
        "Texture distance, HD models" => "高清模型纹理距离",
        "Texture distance, high mat." => "高精度材质纹理距离",
        "Texture distance, lone HD" => "独立高清模型纹理距离",
        "Texture distance, low mat." => "低精度材质纹理距离",
        "Texture distance, medium mat." => "中精度材质纹理距离",
        "Texture distance, objects" => "物件纹理距离",
        "Texture level bias" => "纹理层级偏移",
        "Texture LOD Bias" | "Texture LOD bias" => "纹理 LOD 偏移",
        "Texture quality" => "纹理质量",
        "Texture streaming budget" => "纹理流送预算",
        "Texture streaming quality" => "纹理流送质量",
        "Texture upgrades a frame" => "每帧纹理升级数量",
        "The game's own render scale before upscaling." => "游戏在超分之前使用的渲染比例。",
        "The game's own TAA; upscalers replace it." => "游戏自带的 TAA。启用超分时由超分引擎接管。",
        "This backend supports up to 2x" => "当前后端最高支持 2×。",
        "Time-of-day quality" => "昼夜变化质量",
        "Tinted see-through shadows" => "彩色半透明阴影",
        "Title Render Scale" | "Title render scale" => "原生渲染比例",
        "TOASTS" => "成就通知",
        "Tone-maps each color channel separately when enabled." => "分别对各颜色通道进行色调映射。",
        "Too much can make edges look harsh." => "锐化过强会让边缘显得生硬。",
        "Top Center" => "顶部居中",
        "Top Ctr" => "顶部居中",
        "Top Left" => "左上角",
        "Top Right" => "右上角",
        "top-center" => "顶部居中",
        "top-left" => "左上角",
        "top-right" => "右上角",
        "Touchpad clicks keep their normal controls." => "触摸板按压功能保持不变。",
        "tr" => "土耳其语",
        "Tracks offline achievements and shows the Achievements tab." => {
            "记录离线成就并显示成就页面。"
        }
        "Transfer queues" => "传输队列",
        "Tree quality" => "树木质量",
        "Tree Tessellation" | "Tree tessellation" => "树木曲面细分",
        "Turn it off to remove dark edges live." => "关闭后立即移除暗角。",
        "Turn it on only if your display supports HDR." => "仅在显示器支持 HDR 时开启。",
        "Turn off to hide gameplay shader compile notices." => "关闭后隐藏游戏内的编译通知。",
        "Turns HDR on when Windows has it on for the display." => {
            "跟随 Windows 对当前显示器的 HDR 设置。"
        }
        "Turns off the sliding and fading animations in this menu." => {
            "关闭菜单滑动与淡入淡出动画。"
        }
        "Ultimate Edition" => "终极版",
        "Ultra" => "极高",
        "Ultra Perf" => "超级性能",
        "ultra performance" => "超级性能",
        "Ultra Quality" | "ultra quality" => "超高质量",
        "Ultra Ray-Traced GI" | "Ultra ray-traced GI" => "极高质量光追全局光照",
        "Ultra+" | "ultra+" => "极高+",
        "ultra-perf" => "超级性能",
        "ultra-quality" => "超高质量",
        "Undo" => "撤销",
        "Unlimited" => "不限",
        "Unlocked" => "已解锁",
        "Unsupported values can break the picture." => "不支持的取值可能导致画面异常。",
        "Update channel" => "更新通道",
        "Upscale Quality" => "超分档位",
        "Upscaler" => "超分辨率",
        "Upscaling quality" => "超分档位",
        "Use an NVIDIA RTX GPU or disable DLSS 5 NR" => "DLSS 5 神经渲染需要 NVIDIA RTX 显卡。",
        "Use Beer RR for raw reflections." => "要使用原始反射，请开启 Beer RR。",
        "Use Streamline at 2x or higher on RTX 20/30 or 3x or higher on RTX 40, with the unlocker available and Frame Warp off" => {
            "需使用 Streamline 多帧生成兼容组件，并关闭帧扭曲。"
        }
        "Uses AMD's frame generation on supported GPUs, up to 2×." => {
            "在支持的显卡上使用 AMD 插帧，最高 2×。"
        }
        "Uses CPU-visible VRAM on supported NVIDIA cards." => {
            "在支持的 NVIDIA 显卡上让 CPU 直接访问显存。"
        }
        "Uses Intel's frame generation. Intel Arc supports up to 4×." => {
            "使用英特尔插帧。锐炫显卡最高支持 4×。"
        }
        "Uses more GPU time and video memory. Restart to apply." => {
            "会增加 GPU 负载和显存占用，重启后生效。"
        }
        "Uses native presenter (no Streamline/XeSS FG). Restart needed." => {
            "需原生呈现模式，不兼容 Streamline 和 XeSS 插帧。请重启。"
        }
        "Uses NVIDIA's AI to clean up ray-traced light and reflections." => {
            "用 NVIDIA AI 降低光追照明与反射中的噪点。"
        }
        "Uses PS5 engine and shake tuning on PlayStation" => {
            "仅对 PlayStation DualSense 采用 PS5 的引擎振动参数。"
        }
        "Uses RenoDX to carry the game's SDR grade into HDR." => {
            "使用 RenoDX 将游戏的 SDR 调色应用到 HDR。"
        }
        "Uses the game's motion to generate frames at 2×–6×." => {
            "根据游戏运动信息生成中间帧，支持 2× 至 6×。"
        }
        "Uses W/S for gas/brake and Space for handbrake while driving." => {
            "W 加速，S 刹车，空格键使用手刹。"
        }
        "Using FP16 because bin/dlssnr/fp8 is missing" => "缺少 bin/dlssnr/fp8，已改用 FP16。",
        "Using RR Mode" => "沿用光线重建档位",
        "V-Sync" => "垂直同步",
        "Variable-rate shading" => "可变速率着色",
        "Vehicle Camera Auto-Center" => "驾驶镜头自动回正",
        "Vehicle detail bias" => "载具细节偏移",
        "Vehicle texture limit" => "载具纹理上限",
        "Vibration in the adaptive triggers." => "启用自适应扳机的振动反馈。",
        "Vice City Pack" => "罪恶都市扩展包",
        "Video memory budget" => "显存预算",
        "Video Memory Limit" => "显存使用上限",
        "Video memory the game may use for its assets." => "游戏资源可使用的显存容量。",
        "View Distance" | "View distance" => "视野距离",
        "Vignette (Dark Edges)" => "暗角",
        "VOLUME" => "音量",
        "Volume of the controller speaker." => "调节手柄扬声器的音量。",
        "Volumetric full resolution" => "全分辨率体积效果",
        "Volumetric lighting quality" => "体积光照质量",
        "Volumetric ray-march quality" => "体积光线步进质量",
        "Volumetrics Quality" | "Volumetrics quality" => "体积效果质量",
        "VRAM" => "显存",
        "VRAM cap" => "显存上限",
        "VRR" => "可变刷新率",
        "VSync" => "垂直同步",
        "VSync at 60 Hz or below limits frame generation to 2x" => {
            "60 Hz 及以下开启垂直同步时，插帧仅支持 2×。"
        }
        "Waits for the display so frames never tear." => "等待显示器刷新以避免画面撕裂。",
        "Water Disturber Order" | "Water disturber order" => "水面扰动顺序",
        "Water lighting quality" => "水体照明质量",
        "Water Quality" | "Water quality" => "水体质量",
        "Water reflection height" => "水面反射高度",
        "Water reflection width" => "水面反射宽度",
        "Water screen-space reflection" => "水面屏幕空间反射",
        "Water simulation quality" => "水体模拟质量",
        "Water tessellation" => "水面曲面细分",
        "Water wave simulation" => "波浪模拟",
        "Weapon texture limit" => "武器纹理上限",
        "Weather fix" => "天气修复",
        "When off, achievement capture and disk writes are disabled." => {
            "关闭后不再记录成就，也不写入磁盘。"
        }
        "Whether the driving camera swings back behind the car." => "驾驶时让镜头自动回到车后。",
        "Why?" => "原因",
        "Window Mode" | "Window mode" => "窗口模式",
        "Windowed" => "窗口化",
        "Works on RTX 40/50 without Streamline. Restart to apply." => {
            "支持 RTX 40 和 50 系列，无需 Streamline。请重启。"
        }
        "XeSS 3x and 4x require Intel Arc" => "XeSS 的 3× 和 4× 仅支持英特尔锐炫。",
        "XeSS supports up to 4x on Intel Arc" => "英特尔锐炫上的 XeSS 最高支持 4×。",
        "Zero keeps the original brightness." => "设为零可保持原始亮度。",
        "zh-CN" => "简体中文",
        "zh-TW" => "繁體中文",
        _ => source,
    }
}
