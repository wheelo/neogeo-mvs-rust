# HD tile atlases (L3): replacing sprite/tile art with higher-resolution versions

`portable-kof98` / `portable-kof97` 的 4K 分三层（见 `BIOS-BOOT.md` §12）。本文讲 **L3**：
把卡带的 **8×8 / 16×16 tile** 换成高清版本，这是唯一能"增加细节"的做法。

## 可行吗？——可行，但有三个必须接受的约束

1. **没有官方高清素材**。原版是 320×224 索引色像素画，高清图需要你**自己画或生成**（AI 超分），
   并确认你有权使用。项目不附带任何美术。
2. **存"调色板索引"还是存"RGB"？** 这是关键取舍：
   - 存**索引**（本项目实现）：换装（KOF 的 A/B/C/D 配色）仍然生效，因为颜色在绘制时由调色板决定；
   - 存 **RGB**（AI 重绘通常输出 RGB）：颜色被"烤死"，换装会错——必须为每套配色各存一份，
     体积/工作量成倍。
3. **"角色外观漂移"只能靠人工验收**：高清 tile 必须逐帧对比原版，不能只信模型输出。

## 已实现的骨架（可用）

```sh
# 1) 从卡带生成"最近邻基线"图集（不改画，只把每个索引像素放大 N×N）
portable-kof97 hd-atlas <roms> --out hd.hdat --scale 4 [--sprites]

# 2) 生成"原生 vs 图集"并排对照图（验收用）
portable-kof97 hd-sheet <roms> --atlas hd.hdat --out compare.png \
    --tiles 32 --filter nearest --width 1200 --height 800

# 3) 用图集**渲染整帧**（已接入渲染主循环）
portable-kof97 run <roms> --bios <bios> --instructions 9000000 \
    --atlas hd.hdat --shot frame-hd.png      # 输出 (320S)x(224S)

# 4) **逐帧自动对比**（轮廓漂移检查），可带输入脚本、输出 Markdown 审核清单
portable-kof97 hd-check <roms> --bios <bios> --atlas hd.hdat \
    --frames 4610 --stride 100 \
    --input scripts/review-demo.txt --out review.md
```

- `hd-check` 用"哨兵调色板"把每帧渲染成**轮廓掩码**（不透明=白色），将 HD 帧的 S×S 块
  与原生像素逐个对比：**颜色可以不同（那正是 HD 的意义），但轮廓不能变**。输出
  `{帧号: 不匹配像素数, bbox}`，超过阈值即报警，并给出最差帧与（可选）该帧图片。
- 判定语义：只抓**外形**变化（抓不到亚像素级的 1 行损失，这是有意为之——那不算“角色漂移”）。
- 实测（KOF'97，4× 图集，BIOS `sp-s2.sp1`）：
  - **现场重新生成**的最近邻图集，46 个采样帧 → **0 不匹配**（HD 几何与原生完全一致）；
  - 旧图集（在精灵 HD 几何修正**之前**生成）→ 帧 100/200 共 2635 处不匹配，bbox `(24,2)-(319,223)`；
  - 抹掉精灵 tile → 3916 处不匹配。工具第一次跑就抓出了“图集是旧的”这件事。

- `Lspc::render_hd()` 是新的整帧入口：FIX 与精灵两层都按 `scale` 从图集逐像素采样，
  输出 `(320·S)×(224·S)`；没生成过的 tile 自动回退到 ROM 解码（复制 S×S）。
- 原有 `render()`/`render_frame()` **完全未改**，所以机器精确的 320×224 像素不变。
- 单测：`hd_render_at_scale_one_matches_native`（**1× 与原生逐字节相同**）、
  `hd_render_replicates_pixels_in_blocks`（S×S 块均匀）。
- `--atlas` 也可用于 `frame` 命令。

**实测**：KOF'97 生成 4× 图集（65 536 sprite + 4 096 fix，约 260 MB），`run --atlas` 输出
**1280×896** 的启动画面（SNK 标志按 4× 正确渲染）。

## 容器格式（`HDT1`，便于外部工具写入）

```
"HDT1"                      4 bytes magic
u32  scale                  整数放大倍数
u32  sprite_stride          = scale*16
u32  fix_stride             = scale*8
u32  sprite_len             字节数（可能为 0）
u32  fix_len                字节数
byte[...]  sprite 索引图     每个 tile: sprite_stride^2 字节（调色板索引 0..15）
byte[...]  fix 索引图        每个 tile: fix_stride^2 字节
```

所有整数**大端**。每个 tile 的索引图是行优先：`idx[y*stride + x]`。
sprite 层 tile 数 = `SPRITE_TILES` = **65 536**（SCB2/SCB3 给的是 16 位 tile 号，可寻址上限；
对应 8 MiB 精灵数据），fix 层 = **4 096**（`FIX_TILES`）。4× 时 sprite 区 256 MiB、fix 区 4 MiB。
固定 tile 的**解码顺序**与卡带一致（`video::fix_tile_pixel` / `video::sprite_tile_pixel` 是权威定义）。

外部（Python/AI）工具只需：解码原 tile → 超分/重绘 → **量化回 0..15 的索引** → 写回对应偏移。
量化时请用该 tile 实际使用的 16 色子调色板，否则会丢色。

## 输入脚本：让检查覆盖菜单与对战

`--input <file>` 按**帧号**驱动手柄（VBlank 计数，和 `--frames` 是同一套编号）。格式很小：

```text
# 注释：以 # 开头的行忽略
## 900 title / menus          # 分段标签：从第 900 帧起的采样归入这一段
8800-8820 start              # 第 8800..=8820 帧按住 START
9000 right                   # 单帧按下
9040 right+a                 # 同时按两个
9100 p2:start                # p2: 前缀表示 2P
```

- 按键名：`up down left right a b c d start select coin`；
- 一个范围内按钮**保持按住**，范围外视为全部松开；
- 同一帧可以写多行，按钮叠加；
- 脚本最后一个帧号大于 `--frames` 时，运行长度自动延长到该帧（并打印提示）。

对 `run` 同样有效：`portable-kof97 run <roms> --bios <bios> --instructions N --input script.txt`，
用来把 BIOS/卡带驱动到某个状态再观察（例如按 `coin`+`start` 进菜单）。
`scripts/review-demo.txt` 是一份起步脚本（仓库内 `portable-kof98/scripts/review-demo.txt`）：帧号按
`BIOS-BOOT.md` 的阶段给出大概值，需按你自己的运行调整。

## 批量审核清单：`hd-check --out *.md`

`--out` 的扩展名为 `.md`/`.markdown` 时写**审核清单**（其它扩展名仍写最差帧 PNG）。清单包含：

- 元数据：ROM 集、图集与 scale、脚本、运行帧数/采样步长、容差；
- **总览**与**分段汇总**（每个 `##` 标签一段：采样数、超阈值帧数、最差帧、FIX/精灵像素数）；
- **逐帧表**：`帧号 | 分段 | 不匹配数 | FIX | 精灵 | bbox | 涉及的 FIX tile`；
  行数超过 400 时只保留首尾并标注省略；
- **FIX tile 待查表**：按不匹配像素数排序，给出 tile 号与出现的帧号；
- **结论**：0 不匹配即 “no silhouette drift”；否则指名先看哪个 FIX tile（或说明漂移在精灵层）。

像素归因：每个不匹配的原生像素查该位置的 FIX 单元（`col*32+row`）；该单元在**此刻**的 FIX
平面里不透明就记到那个 FIX tile 上，否则记到精灵层。所以清单里的 tile 号就是你要在编辑器里
打开的那一块；若启动早期 FIX 平面为空（BIOS 文字用 BIOS 字库，不在这张图集里），漂移只会记在
精灵层——这是正常结果。

**图集必须与当前渲染器同版本**：本次实测中，一份在精灵 HD 几何修正**之前**生成的 4× 图集，被当场
报出 2635 处轮廓不一致（帧 100/200）；重新生成后 46 个采样帧全部 0。改了 `render_hd` 或 tile
解码后就重新跑 `hd-atlas`，否则清单里的“漂移”其实是图集过期。

## 还没做的（诚实）

- **RGB/AI 模式**：现在图集存的是索引，AI/重绘工具需**量化回 0..15 索引**（用该 tile 实际
  使用的 16 色子调色板），否则会丢色；若要“烤死颜色”的 RGB 图集，需为每套配色（A/B/C/D）各存一份。
- **美术本身**：项目不提供高清素材，需你自己画或生成并授权。
- **图集编辑工具**：容器格式已足够简单（见上），但本项目只提供“读/写/最近邻生成”，不提供画笔或
  超分器；那部分在外部完成。

## 一句话

L3 在**架构上可行、管线已跑通并验证**（索引图集 + 逐 tile 对照 + 逐帧轮廓清单 + 输入脚本）；
真正的成本在**美术**（自己画/生成 + 授权）与**逐帧人工验收**；项目不会替你“发明”原画。
