# 实现状态

本文件盘点三套冻结 Python 参考实现的复刻进度、验证体系与已知边界。冻结参考项目
只读，任何 Rust 代码都必须能在其中找到依据；禁止为通过 1:1 比对而硬编码结果。

## 交付形态

单一可执行文件 `atrac3.exe`，`[dependencies]` 为空（零依赖），涵盖：

| 能力 | 档位 | 参考实现 | 一致性 |
| --- | --- | --- | --- |
| 编码 | ATRAC3 LP2 (132 kbps) | `参考项目` | 输出逐字节 1:1 |
| 编码 | ATRAC3 LP4 (66 kbps) | `参考项目` | 输出逐字节 1:1 |
| 编码 | ATRAC3plus 10 档 32-352 kbps | `参考项目` | 输出逐字节 1:1 |
| 解码 | SP / LP2 / LP4 | `atrac_decoder` 0.1.1（`src/decoder/`） | PCM 逐字节 1:1 |
| 解码 | ATRAC3plus 10 档 | `ATRAC3plus_R179` 解码侧 | PCM 逐字节 1:1 |
| 容器 | EA3/OMA、RIFF/WAVE、AEA、裸码流 | 同上 | 自动识别 |
| 元数据 | 标签 / 封面 / strip / compare / inspect | `atrac_metadata.py` + M1 补充接口 | 逐字节 1:1 |
| 标签源 | FLAC / OMA / 裸 ID3v2.3 | 同上 | 逐字节 1:1（`ImportPolicy::Reference`） |
| 标签源 | RIFF/WAVE（`id3 ` chunk + `LIST/INFO`，ID3v2.2 / 2.3 / 2.4） | 无参考依据，按 LAME / rune 共识新增 | 参考路径零行为变化 |

编码与解码路径严格隔离：`src/lp2.rs`、`src/lp4.rs`、`src/atrac3plus/` 三条编码管线
互不共享可变态；`src/decoder/` 与 `src/decode.rs` 只读码流，不参与任何编码决策。

## 模块划分

| 路径 | 规模 | 职责 |
| --- | --- | --- |
| `src/main.rs` | 1 550 行 | 命令行解析、模式派发、进度渲染选择、控制台文案落点 |
| `src/lp2.rs` / `src/lp4.rs` | 13 KB / 38 KB | LP2 / LP4 编码管线编排 |
| `src/atrac3plus/` | 126 个文件 | 3plus 编码器与解码器（位平面 / 增益 / 音谱 / 音调 / 状态机 / 合成 / 封装） |
| `src/decoder/` | 25 个文件 | SP（ATRAC1 族）与 ATRAC3（LP2 / LP4）解码器 |
| `src/decode.rs` | 841 行 | 解码用例规划：容器探测、码率推断、PCM 长度、分批进度、WAV 封装、SHA-256 |
| `src/metadata.rs` / `src/cli_plus.rs` | 43 KB / 10 KB | OMA 元数据引擎与 3plus 档位/元数据命令行支撑 |
| `src/tag_source.rs` | 687 行 | 标签源发现层: RIFF 块表遍历、ID3v2.2 / 2.3 / 2.4 与 `LIST/INFO` 归一化、`SourceReport` 全量交代 |
| `src/progress.rs` | 10 KB | 进度条与百分比两种渲染器、ETA、速率 |
| `src/x87asm.rs` / `src/stage09.rs` | — | 冻结实现里 x87 双精度语义的等价复现与调用约定约束 |

常量与系数一律由闭式函数生成或以源码内数值数据表达，运行时不读取任何参考项目的
`.bin` 固定参数文件；`tools/verify_provenance.py --scope` 用于证明编解码器引用的
数据集没有越界。

## 验证体系

- 自动化测试：49 个测试组 / 180 项，全部通过（公开树含 8 组 / 68 项，golden 语料不随
  公开树发布）。
  `cargo test --release --offline -j 8 -- --test-threads=1`
- Golden fixture：`tests/data/` 121 个文件，全部由 `tests/gen_*.py` 从冻结参考再生成，
  `python tools/verify_provenance.py --scope --goldens` 共 17 项检查通过。
- 中间层逐值比对：`tests/*_parity.rs` 覆盖 x87 浮点语义、MDCT、模式决策、量化、
  比特分配、增益 FFT、音调与合成窗。
- 端到端：`tests/e2e_profiles.rs`、`tests/e2e_real_audio.rs`、`tests/plus_e2e_encoder.rs`
  对完整产物逐字节比对；`tests/cli_stdin_parity.rs` 验证管道输入与文件模式产物相同。
- 解码：`tests/decoder_parity.rs` 对齐参考向量，`tests/cli_decode_parity.rs` 以子进程
  驱动 exe，覆盖容器识别、WAV 头一致性、stdout 纯净度、位置参数 `-`、
  stdin/stdout 双 `-` 与进度流隔离。

全曲回归（4:39 立体声，`testwav/song06.wav`）：

| 档位 | 产物 | SHA-256 |
| --- | --- | --- |
| LP2 | `song06.oma` 4 628 832 B | `C2FA86155FC7C5C90FF234D4F8985FBCD0B5F11784B05B5A82F49BD6635F01CC` |
| LP4 | `song06.oma` 2 314 464 B | `19417C0B6E94F1BE20081385891964204F6300A6D5E5685D8A01959D681CDC5A` |
| 3plus 352 解码 | `song06_plus.wav` 49 371 756 B | `4999248E9C3D1031AB020C5EF4D1D5CB1782DDFC339330FDE10CD792620604B9` |

## 命令行契约

- 进度：stdout 为控制台时渲染进度条（写 stderr）；stdout 被管道接管时改写
  `Progress: N%` 百分比行（写 stdout），沿用 lame / flac / oggenc 约定。
- 解码结果写到 stdout（`--decode --stdout`、`-o -` 或位置参数 `-`，含输入输出
  同时为 `-` 的纯管道）时，stdout 只承载 44 字节 RIFF 头加 PCM，横幅、进度、
  摘要与 `PCM SHA256` 一律改道 stderr，因此可直接 `atrac3 --decode - - < x.oma | mpv -` 播放。
- foobar2000 自定义编码器使用 `--stdin -o %d` 且刻意不写 `%s`，由 foobar2000 用管道
  投递解码后的 PCM；输出格式页需关闭标签/封面/ReplayGain 传递。管道模式勿加 `-q`
  （`-q` 后两条流都是 0 字节，foobar2000 取不到百分比），ATRAC3plus 档位还需
  `--minimal-header` 或 `--content-id`，否则拒绝写 EA3 头。

## 已知边界

- 零依赖，因此不直接打开声音设备；播放需管道交给 mpv / ffplay / VLC。
- 编码输入要求立体声 / 44.1 kHz / PCM 16 bit WAV；其他格式先由外层解码。
- SP 裸码流缺少自描述信息，需 `--sp`（必要时 `--sp-tail-zero`、`--input-channels`）提示。
- EA3 容器不承载 SP 码流。
- 标签源分两层。参考层只认偏移 0 魔数命中的三种形态（FLAC / 带标签 OMA / 纯 ID3v2.3），
  且只接受 ID3v2.3，至今不变，golden 语料的字节级 1:1 依赖它。RIFF/WAV 交给
  `src/tag_source.rs` 发现层：内嵌 `id3 ` chunk（ID3v2.2 / 2.3 / 2.4 入站归一化为 v2.3）
  与 `LIST/INFO` 都能读，标签块位于 `data` 之前或之后都算。
- ID3v1、APEv2、MP4 `udta` 仍不作为标签源，唯一绕法是把 `id3 ` 块切成裸 ID3v2.3 文件再喂给
  参考层。
- WAV 标签搬运是显式开关，编码与解码都要 `--keep-tags`；默认两侧关闭（参考输出无标签），
  导出时只写 `id3 ` 而不写 `LIST/INFO`，避免同一信息出现两个真相。
- 编码与元数据仍是两段式: 先编码落盘，再应用 `--metadata-from` / `--cover`。音频已经落盘后
  标签源出错默认只警告并以 0 退出，`--strict-tags` 恢复非 0；输出文件本身写失败始终致命。
  详见 `docs/metadata_m1_analysis.md` §10-§13。
- `src/decoder/` 源自 GPL-3.0-or-later 的 `atrac_decoder` 0.1.1，整个二进制的发布
  许可证随之变为 GPL-3.0-or-later（见 `LICENSE` 与 `Cargo.toml`）。
