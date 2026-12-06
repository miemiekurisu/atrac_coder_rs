# ATRAC3plus 编码器移植状态与后续计划

参考: ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate（239 文件, 冻结, 只读分析用）。
Rust 侧全部隔离在 src/atrac3plus/encoder/，CLI 入口 src/main.rs::run_plus 与 src/cli_plus.rs。
LP2 / LP4 代码路径完全不共享这些模块，回归由 tests/e2e_profiles.rs 的 4 个受保护 SHA 守住。

## 1. 分层状态

| 层 | 参考文件 | Rust 模块 | 状态 |
| --- | --- | --- | --- |
| 调度 | native_stream_schedule.py | encoder/schedule.rs | 1:1 完成 |
| 核心状态机 | encoder_candidate.py EncoderCore | encoder/core.rs | 1:1 完成, DSP 挂钩为 trait |
| Process 适配 | encoder_stream.py | encoder/stream.rs | 1:1 完成 |
| EA3 容器 | ea3_container.py | encoder/container.rs | 1:1 完成 |
| 前端 | front_seed_r82.py 等 11 个切片 | - | 部分: 增益链(见 6.7)、MDCT 链(见 6.8)与频谱链 front_spectral_r81(见 6.6/6.9)已完成, 仍缺 front_seed_r82 |
| 侧信息写入层 | native_wl_modes.py, native_sf_modes.py, native_sf_writer.py, native_spectrum.py, native_frame_tail.py, native_extra_noise.py, native_final_guard.py, native write_bits 与 VLC 位放置 | encoder/writer/{bits,vlc,state,wl_modes,sf_modes,sf_writer,frame_prefix,frame_tail,noise,final_guard}.rs | 1:1 完成, tests/plus_writer.rs 516 例 bit-exact; 码本取烘入 array, 不读 native_vlc_tables.json |
| 频谱层 | native_encoder_sf.py, native_spectral_metric.py, native_score_control.py, native_seed_wl.py, native_seed_spectral_input.py, native_spectral_post.py | encoder/dsp/spectral/{sf,metric,score,seed_wl,seed_input,post}.rs | 1:1 完成, tests/plus_dsp_spectral.rs 1180 例 bit-exact, 另 tests/plus_dsp_spectral_tables.rs 10 项常量溯源 |
| 增益 FFT 内核 | native_gain_fft.py (reference 0x2889f0) | encoder/dsp/gain_fft.rs | 1:1 完成, 72 例 bit-exact |
| 分析滤波器组 D1 | native_analysis.py, encoder_frontend.py, native_stereo_mix.py, native_stereo_ramp.py | encoder/dsp/analysis.rs, frontend.rs, mix.rs, ramp.rs | 1:1 完成, tests/plus_dsp_front.rs |
| x87 超越函数与立体声前端 D2 | native_x87_transcendental.py, atan_candidate.py, stereo_activation_r78.py, native_mix_decision_r51.py, stereo_front_r78.py | encoder/dsp/dd.rs, transcendental.rs, constants.rs, activation.rs, mix_decision.rs, stereo_front.rs | 1:1 完成, tests/plus_dsp_d2.rs |
| 几何与增益相关 D3 | native_geometry.py, native_gain_correlation.py | encoder/dsp/geometry.rs, gain_correlation.rs | 1:1 完成, 2289 例 bit-exact |
| 短窗 tone FFT | native_short_fft128.py (reference 0x2889f0) | encoder/dsp/short_fft.rs | 1:1 完成, 复用增益 FFT 内核, 76 例 bit-exact |
| tone 检测层 | native_encoder_tone_quant.py, native_encoder_tone_accept.py, native_tone_front.py, native_tone_stereo.py, native_tone_activation.py | encoder/dsp/tone/{quant,accept,front,stereo,activation}.rs | 1:1 完成, tests/plus_dsp_tone.rs 2460 例 bit-exact |
| 增益调度层 D4 | front_gain_r79.py, front_gain_r80.py, gain_scheduler_r80.py 与 12 个 native_gain_* 切片 | encoder/front_gain.rs, encoder/gain_scheduler.rs, encoder/dsp/gain_{curve,schedule,candidates,candidate_history,control,modes,overflow,detector_front,window_sync,pre_sync_peak,stereo_post}.rs | 1:1 完成, tests/plus_gain_d.rs + tests/plus_gain_e.rs bit-exact |
| MDCT 层 D5 | native_encoder_gain.py, native_mdct.py, native_mdct_final.py, mdct_schedule_r80.py, front_mdct_r80.py | encoder/dsp/{encoder_gain,mdct,mdct_final}.rs, encoder/mdct_schedule.rs, encoder/front_mdct.rs | 1:1 完成, tests/plus_mdct_f.rs 1302 行 transcript bit-exact, 覆盖 10 档码率 |
| 位分配层 | native_{quantizer,score,wl_cost,zero_reduce,budget_priority,cost,initial,budget_reduce,budget_pipeline,budget_schedule}.py | encoder/alloc/{quantizer,score,wl_cost,zero,priority,cost,initial,threshold,pipeline,schedule}.rs | 逐函数 1:1 移植完成(见 6.9), 编译与既有 102 例全绿; golden oracle 待接入 |
| 后端组帧 | backend.py | - | 未移植 |

已完成层的证据: tests/plus_encoder_parity.rs 用 work/gen_plus_encoder_golden.py 生成的
tests/data/plus_encoder/framing.bin（866 行 / 26579 字节, magic PEL1）逐行比对状态机轨迹。

## 2. 调度层的常量与语义（不得凭记忆改）

- BLOCK_SAMPLES = 2048, PCM_BYTES = 8192, CODEC_DELAY_SAMPLES = 0x3800
- STARTUP_COUNT = 0x3800 // 2048 = 7, FIFO_DELAY = 5
- INITIAL_DRAIN_COUNT = (0x3800 + 0x96f) // 2048 + 1 = 8
- drain_count(v) = (0x3800 + v + 0x16f) // 2048 + 1, 合法 v 为 1..2048; v = 2048 时等于 9
- input_blocks = ceil(samples / 2048), pq_blocks = input_blocks + 9,
  output_frames = pq_blocks - 7

Mode2Output 的门是 needs_serialization = startup <= FIFO_DELAY，不是 startup == 0。
因此 "序列化次数" != "输出帧数": 前 2 次调用完全不序列化, 随后 5 次序列化只填延迟槽,
只有弹出的帧才计入载荷。

## 3. 参考 EncoderStream 的停止条件

- _group: blocks = ceil(len(data)/8192)；非 final 且 lower_frames == 0 且 blocks < 7
  直接返回 E_CODEC_INPUT (0x80040402)。
- target = blocks - (7 if lower_frames == 0 else 0)，final 时再加 drain_count(2048) = 9。
- 尾部零头在 upper dispatch 里被补齐成整块，所以尾部也按 2048 有效样本重载 drain 计数。
- final 的排空循环条件是 while len(out) != target，配合 core.remaining 会自然终止；
  两个门任何一个先满足都算正常结束，不要写成固定 9 次排空。
- 载荷超过 LOWER_FRAME_CAPACITY * target + LOWER_CAPACITY_OVERHEAD 触发
  post_capacity_error，之后任何可能分派的调用都抛 NativeRecoveryRequired；
  Rust 用 EncoderError::Recovery 表达，唯一出路是关流重建。

## 4. 实测计数器表（参考 EncoderStream + 计数 stub core, work/m1_stream_oracle.py）

| PCM 字节 | core 调用 | 序列化 | 输出帧 |
| --- | --- | --- | --- |
| 4096 | 10 | 8 | 3 |
| 8192 | 10 | 8 | 3 |
| 65536 | 17 | 15 | 10 |
| 163840 | 29 | 27 | 22 |
| 262144 | 41 | 39 | 34 |
| 266240 | 42 | 40 | 35 |

同一张表被 tests/plus_stream_feed.rs 固化，并与 CLI 的流式喂入逐事件比对
（tests/plus_stream_feed.rs::cli_stream_matches_one_shot_dispatch_schedule）。

## 5. CLI 喂入契约（关键, 与 0x80040402 直接相关）

参考 ea3_container._encode_file 是一次性 session.process(pcm, 2)。
CLI 面对整张专辑不能这么做，实测确定的等价契约是:

1. 以 4096 字节 WAV 块读取, 累积到 0x40000 (PROCESS_BUFFER_BYTES) 暂存;
2. 只要还没到文件末尾, 就用 flag = 0 整块喂入 —— flag 0 只缓冲并在
   pending == 0x40000 边界分派, 不递增 flag1_calls, 因此永不触碰 startup 门;
3. 文件末尾把剩余暂存用 flag = 2 喂入, 由它做 final 排空。

反例: 每个 4096 块用 flag = 1 喂。flag 1 每次都会分派 pending // 8192 * 8192 字节,
第 2 次调用 blocks = 1 < STARTUP_COUNT 且 lower_frames == 0, 立刻 E_CODEC_INPUT。
这一条由 tests/plus_stream_feed.rs::per_wav_block_flag_one_is_rejected_by_the_startup_gate 固化。

细节: 若某个块恰好是文件最后一块, 必须走 flag = 2, 否则 final 语义丢失, 尾部会丢帧或重帧。
## 6. 移植规模与逐层说明

规模是移植起步时的一次快照, 6.1 起按层记录完成情况与踩坑。

以 encoder_candidate.py + backend.py 为根做传递 import 闭包（work/plus_dsp_closure.py 实测）:
99 个模块 / 8627 行 / 377 KB。最大的两块是 FFT 与增益 FFT:

- native_gain_fft.py 1483 行 / 46828 B
- native_short_fft128.py 1478 行 / 46295 B
- 其余: native_parser.py 242, native_tone_direct.py 183, native_spectrum.py 181,
  native_gain_schedule.py 170, native_codec_config.py 166, native_frame_tail.py 134 等

常量表: 6 个 JSON 共 631 KB（native_vlc_tables.json 438543 B 占大头, 另
encoder_books.json 56565 B, post_budget_tables.json 29315 B, sf_mode_tables.json 4096 B,
tone_fft_tables.json 3642 B, wl_cost_tables.json 120 B）+ 128 个 .bin 约 40 KB。

按仓库约定, 这些 .bin/.json 不允许被 Rust 运行时读取, 也不允许作为资源打包。
必须: 能推导的用函数生成（窗口系数 / 旋转表 / 码长表一类可推导的用 const fn 生成）,
纯查表项（VLC 码本 / 码书 / 几何表）烘成 Rust array / 静态矩阵, 并由 parity 测试锁死内容。

### 6.1 增益 FFT 内核（已完成，native_gain_fft.py）

参考是一个 x86 静态展开的标量 FFT（1483 行虚拟机指令），x87 寄存器栈把每个蝶形中间量
保持在寄存器里，只在写回内存时窄化成 binary32。移植方式：

- work/fft_dag.py 在参考指令流上做符号求值，得到 64 点 1614 / 128 点 3778 个节点的 DAG；
- work/fft_simplify.py 做常量折叠 + CSE（活跃性分析确认没有死节点），并用参考本体在 25 组随机输入上
  验证化简后的程序逐字相同（64 点 1034 op / 128 点 2442 op）；
- work/fft_rust_gen.py 把化简后的程序静态翻译成 Rust，中间量全部 f64，
  只在参考写回内存的位置插入 rnd()（f32 往返），语句顺序与操作数顺序一一对应；
- work/gen_plus_gain_fft_golden.py 直接调用冻结的 native_gain_fft.py 生成
  tests/data/plus_dsp_gain/gain_fft.golden（72 例：零 / 带符号零 / 次正规 / 2 的幂 /
  大数 + 极小数 / 各量级随机噪声），tests/plus_gain_fft.rs 逐字比对输入输出 binary32 字。

旋转因子不来自任何 .bin：TWIDDLE / TWIDDLE64 的每一项都在生成时用闭式
sin(pi * j / 64)（及其一半）校验过，因此烘成 array 而不违反不读 bin 的约定。

### 6.2 几何与增益相关（已完成，native_geometry.py + native_gain_correlation.py）

两个叶子都不含 FFT，规模小但语义是硬编码查表加边界分支。位精确的关键点：

- 几何: units 取 0..32; bands = BAND_TABLE[units] + 1; flags 非零且 config >= 13 时
  units 强制为 32; groups = GROUP_TABLE[units] + 1（units 为 0 时 groups 为 0,
  GROUP_TABLE[0] = 0x40 是永远读不到的死项）; corr_bands 仅在 bands < 16 且 flags
  为奇数时抬到 16。两张表与初值 0x426FFFFF 原本在 .bin 里, 已烘成 arena 常量
  CORRELATION_BAND_TABLE_BIN / SF_GROUP_TABLE_BIN / CORRELATION_INITIAL_BIN。
- 带数: band_count(rate) = BAND_TABLE[UNIT_COUNT[RATE_CONFIG[rate]]] + 1, 未知码率
  抛 KeyError; 10 档码率给 6 / 10 / 11 / 11 / 11 / 12 / 13 / 16 / 16 / 16。
- 打分: sums 先按 f64 相加再窄化一次; max 平局取左; ratio 在同零或差分为零时取
  SMALL_RATIO, 单侧为零时取 1.0, 否则 f32(difference / max); score 走 scaled_log,
  ratio 恰为 1.0 时结果是负零, 因此 golden 用 binary32 hex 而非十进制比对。
- 状态机: process 先给 recent / older 两条 16 格历史做快照, 再逐带改写 energy,
  最后整体轮转; 带数 17 在轮转之前抛 IndexError 且 0..15 带已经改过, 带数 0 先轮转
  再除零抛 ZeroDivisionError, golden 把这两个错位都覆盖了。

两处有意的实现差异（参考分支在合法输入下不可达）: Rust 侧带数取 usize, 不移植 Python
的负数切片语义; 残差形状 2 x 16 x 128 由类型保证, 替代参考里的 ValueError('stereo bands')。

证据: work/gen_plus_dsp_d3_golden.py 只调用冻结的 native_geometry.py 与
native_gain_correlation.py, 生成 tests/data/plus_dsp_d3/plus_dsp_d3.golden
（N/B 两行头 + 4578 行 T/R, 共 2289 例）与 residuals.bin（37 帧 2 x 16 x 128 f32,
sha256 4b6e8f58）, tests/plus_dsp_d3.rs 逐 token 比对全部返回与异常种类。

### 6.3 前端链 front_gain_r79..front_seed_r82 的真实闭包（实测依赖）

五个 front_* 切片本身只有 2214/567/1110/1621/1862 B, 但都是编排层, 每层再拉原生模块。
front_gain_r79 一层就要求: stereo_start_44100.bin（要烘进 arena）、native_codec_config、
native_band_history、native_tone_residual_pipeline、native_tone_pipeline、
native_tone_activation、native_tone_front、native_encoder_tone_residual、
native_gain_pipeline、native_gain_preanalysis。往后的 front_mdct_r80 再加
gain_scheduler_r80 + mdct_schedule_r80, front_spectral_r81 再加 native_spectral_post /
native_spectral_metric / native_score_control / native_seed_wl, front_seed_r82 再加
native_score_seed / native_seed_sharing / native_initial / native_gain_stereo_post。

结论: 前端链要按叶子模块一个个带 golden 移植, 不能按 front_* 文件粒度推进。

一个省掉重复移植的关键实测（work/fft128_identity.py）: native_short_fft128.py 与
native_gain_fft.py 的 128 点路径确实就是同一段 reference 0x2889f0 的两份翻译。早先一版探针得出
相反结论, 原因是 native_gain_fft.scalar_fft 返回新 tuple 而不是原地修改入参, 探针拿没被改过
的输入去比, 于是 2002 例"全都不一样"; 改用返回值之后 2002 例（含 1e-30 / 1e30 极值与全零）
binary32 逐字相同, 单位冲激两边都给 [1,1,1,0...]。所以 tone 路径复用 encoder/dsp/gain_fft.rs,
不必把 1478 行机器翻译再抄一份, 细节见 6.4。

### 6.4 短窗 tone FFT（已完成，native_short_fft128.py）

tone 检测器经 native_tone_pipeline.short_power 调 native_short_fft128.scalar_fft128, 输入是
分析滤波器组 256 点带窗的后 128 点（native_tone_activation.late_gate 取 bands[ch][b][128:]）。
既然 6.3 的实测证明它与增益 FFT 同源于 0x2889f0, Rust 侧的做法是保留名字而共享内核:

- encoder/dsp/short_fft.rs 只提供 tone 路径的调用约定（不在原地写, 返回
  (DC, Nyquist, 复数对) 打包, 即 short_power_tail 的输入形状）, 计算委托给
  gain_fft::scalar_fft128;
- work/gen_plus_short_fft_golden.py 只调用冻结的 native_short_fft128.py 生成
  tests/data/plus_dsp_short/short_fft.golden（76 例 / 157 KB: 零 / 带符号零 / 次正规 /
  2 的幂 / 2.4e34 与极小值混排 / 各量级噪声 / 冲激、斜坡、半正弦与 Hann 窗、单音双音、
  chirp、方波, 再加 6 种 PCM 经 native_analysis.filter_first + analysis_transform 得到的
  24 行真实带窗）;
- tests/plus_short_fft.rs 做三件事: 逐字比对 golden; 用 512 组随机加 8 组结构化字把
  short_fft128 与 gain_fft128 钉成同一个内核（任何一侧被改歪都会在这里失败）; 确认它不
  原地改输入且可重复调用。

golden 仍然完全出自原生参考, 因此"复用"没有削弱位精确证据, 只是让 encoder/dsp 少一份
2442 op 的机器翻译。

### 6.5 tone 检测层（已完成）

encoder/dsp/tone/ 下五个子模块与冻结参考一一对应: quant（native_encoder_tone_quant.py 的
幅度/相位索引与两处量化）、accept（native_encoder_tone_accept.py 的候选筛选与残差扣除）、
front（native_tone_front.py 的 early reject、energy128、rank_desc、band_weights、
detector_windows）、stereo（native_tone_stereo.py 的 stereo_score / stereo_flags）、
activation（native_tone_activation.py 的 short_power_tail、spectrum_features、late_gate、
ToneActivationState）。

oracle 是 work/gen_plus_tone_a_golden.py, 产物 tests/data/plus_dsp_tone/:
2460 例 26 个 tag 的 plus_dsp_tone.golden, 外加 bands.bin（29 x 32768 B）、
samples.bin（24 x 1024 B）、shorts.bin（15 x 512 B）三份 binary32 语料。语料一半来自
song07.wav 真实 PCM 过 EncoderFrontend.analyze_frame 的带窗, 一半是构造的极端样本。

两条 power 通路都被钉住: mode 0 是 short_power_tail 直接吃 packed tail, mode 1 是
native_tone_pipeline.short_power（先 128 点 FFT 再走同一个 tail）。late_gate 与原生一样
不拥有 FFT, 只接调用方给的 PowerFn, 所以两条通路共用同一份 activation 代码。

精度上唯一容易抄错的地方是累加宽度: spectrum_features 的 total 是 binary64 链且不 narrow,
而 late_gate 里 band weight 的总和每一步都 narrow 回 f32。后者是故意的, 全 NaN 语料的
总和因此仍然是 NaN, 走 total <= 1 的 silence 分支而不是被它误判。

生成器里有两条 assert, 对应本轮实际踩到的两个坑:

1. 语料在构造点就必须是 binary32。[f32(1e-6) * v] 和 [1.4e-45] * n 这类式子给的是
   float64, 而 .bin 按 binary32 写盘, 于是 oracle 吃进了夹具无法表达的位模式, Rust 侧
   表现为一整片 1-ULP 差异, 看着像移植错了其实是夹具不忠实。add/addh 现在统一 narrow,
   写盘前再全量校验一遍。
2. 每个 ToneActivationState generation 都要有一行 AS 声明, 由 new_state() 自己 emit。
   漏了的话 transcript reader 会在第一个 AN 上报 no handler for generation。

### 6.6 频谱层（已完成）

encoder/dsp/spectral/ 下七个子模块与冻结参考一一对应: sf（native_encoder_sf.py 的 32 量化
单位峰值、SF 索引、按单位归一、顶部饱和钳位与置零）、metric（native_spectral_metric.py 的
四 lane 峰值均值与两帧时域平均, 含 SpectralMetricState 历史）、score（native_score_control.py
的 mode 到 level 阶梯与均值提升）、initial（native_initial.py 的 score 到字长钳位）、
seed_wl（native_seed_wl.py 的种子字长、立体声消除、下限控制与码本族）、
seed_input（native_seed_spectral_input.py 的 mid/side 差分峰与量化乘子）、
post（native_spectral_post.py 的滞回带交换、副行构建与后端消费的聚合记录）。

oracle 是 work/gen_plus_spectral_golden.py, 产物
tests/data/plus_dsp_spectral/spectral.golden: 1180 例 17 个 kind。浮点一律按 little-endian
binary32 hex 落盘, 大聚合量再叠一层 packed binary32 的 SHA-256, 所以 signed zero、denormal、
inf 和语料里的 NaN 载荷都可观测, 错误分支也按 "!<Exc> <message>" 逐字比对。

溯源由 tests/plus_dsp_spectral_tables.rs 单独钉住 10 项: 单位宽度表、单位偏移前缀和、
64 项 SF 阶梯、superband 映射、两套 superband 单位上限, 以及 14 个标量在烘入 arena 里的
槽位。生成规则全是 const fn: 宽度 16x8 / 32x8 / 64x6 / 128x10, 偏移取其前缀和, SF 阶梯是
base[i % 3] + ((i / 3) << 23) 的位模式, superband 上限取首个几何偏移 >= 128 * band 的单位。
这些式子与 work/probe_spectral_tables.py 对冻结 .bin 的离线实测一致, 运行时不碰参考文件。

一处容易看错的地方: seed_wl.BOUND 与 score_control.LIMITS 是同一张表在两个 .bin 里的两份
拷贝, spectral_metric_constants.bin 又把宽度和偏移表重复了一遍。测试里对这些重复做了交叉
比对, 避免只对齐其中一份。

注: 原 spectral/initial.rs 只有 native_initial.py 的 wordlength_from_score, 已并入 6.9 的
alloc/initial.rs 并在 spectral 侧保留同名 re-export, 语义与错误形状不变。

### 6.7 增益调度层（已完成, front_gain_r79/r80 + gain_scheduler_r80）

参考实现把增益调度切成三层: native_gain_* 是纯函数叶子, front_gain_r79/r80 把它们
拼成"每块一次"的前端帧, gain_scheduler_r80 再叠上码率相关的开关。三个必须照抄的细节:

1. 320 与 352 两档关闭窗口同步器与立体声后级, post 必须是 None 而不是空结构,
   Rust 侧用 Option<StereoPost> 承接, 序列化时区分 None 与空。
2. 分析窗来自 917504 字节的 band 语料, 每 32768 字节切 32 个 128 点窗, 取每段的
   [128, 256) 半区; 语料本身由 tests/data/plus_dsp_tone_b/bands.bin 提供, 测试用
   SHA-256 钉死, 不读参考项目里的 bin。
3. 帧的可观测面只有 encode_frame() 列出的十个字段; 其余内部状态必须靠"下一帧结果"
   间接验证, 所以测试按码率为单位跑连续 8 块, 任何一帧漂了就整条码率后续全红。

验证: tests/plus_gain_e.rs 两条测试。CONST 用与生成器逐字符同构的 canonical grammar
回放 44 个模块常量; DR 回放 48 帧, 每帧结果是整棵字段树自底向上折叠后的 SHA-256,
改一个 grade 就会让第一条 DR 立刻失败（已做变异验证）。

## 7. 唯一需要实现的接口

EncoderCore trait 已经把 DSP 隔成两个挂钩, 分层框架不需要改:

    fn analyze_block(&mut self, raw: &[u8]) -> EncoderResult<u32>   // 2048 样本整块
    fn serialize_frame(&mut self, tone: u32, oldest: u32) -> EncoderResult<Vec<u8>>

对应参考 EncoderCore._step:

    o = front.process(raw)                      # 前端, 每块一次
    hist = (hist + [o.tone])[-3:]               # 只保留最近 3 个 tone
    frame = None
    if output.needs_serialization():            # startup <= 5
        frame = backend(o, from_detector(hist[0]), controls(o, rate), rate)["frame"]
    output.commit(frame)

三个容易搞错的语义:

1. serialize_frame 序列化的是当前 o; hist[0] 只是喂给 from_detector 的检测器输入,
   不是被序列化的那一帧。
2. needs_serialization 为假时 commit 必须收到 None, 收到非 None 参考实现直接抛错;
   Rust 侧对应 Value 类错误, 不能悄悄丢帧。
3. controls(o, rate) 依赖 o 的 spectral / seed / codec_controls 三块, 且 mode >= 27 时
   关闭 WL 与 SF 压缩（48/64/96/160/192/256/320/352 档 cfg >= 27 中的高档）,
   低档还要保留 reserve = 16 与 extended CT。

### 6.8 MDCT 层（已完成, mdct_schedule_r80 + front_mdct_r80）

参考实现把变换层切成"记录 -> 增益斜坡 -> 主/次 MDCT -> 折叠"四段, Rust 侧一一对应:

- native_encoder_gain.py -> dsp/encoder_gain.rs（reference 0x29d480..0x29d6a5）: record 驱动的
  增益斜坡 prepare_gain / gain_mdct 与带缩放, LEVEL_COUNT / INTERP_COUNT / POSITION_LIMIT
  的边界与错误文本照抄。
- native_mdct.py -> dsp/mdct.rs（0x2a0f0f..0x2a1586）: prewindow + 两级蝶形 + 折叠,
  twiddle / indices / windows / first_stage / middle_stage 五张表烘进 RAW_HEX。
- native_mdct_final.py -> dsp/mdct_final.rs（0x2a1586..0x2a161b）: 最后折叠与 SCALE 缩放,
  每一处 native_inverse.f32 都按"binary64 里装 binary32"逐次 round32, 不能合并成 f32 算术。
- mdct_schedule_r80.py -> mdct_schedule.rs（native 296874..296aac）: plan() 给出主窗与次窗的
  调度顺序, secondary_needed() 决定是否补第二窗, 两者只读增益记录不读 PCM。
- front_mdct_r80.py -> front_mdct.rs: 在增益调度帧上追加 mdct_events / mdct_primary /
  mdct_secondary / mdct_window_flags 四个键, 次窗缺失时回退主窗。

一处容易看错的地方: front_mdct_r80 写出去的是 mdct_window_flags（逐带的 g[0] 网格,
encoder_candidate 拿它当 channel_flags）, 而 front_spectral_r81 与 backend 用的
o['flags'] 是 front_gain_r79 从 tone['flags_out'] 传下来的那个标量历史标志
（同时喂给 geometry() 和 spectral_post 的 0x1e 判定）。两份 flags 不能混用。

golden 是 tests/data/plus_mdct_f/plus_mdct_f.golden 的 1302 行冻结 transcript
（C 8 / P 40 / S 160 / E 1054 / D 40, 十档码率全覆盖）: E 行逐条比对 128 点频谱与 64 点
延迟线的原始位, D 行比对整帧 primary/secondary 网格摘要, W 行把输入 PCM 语料钉在摘要上。
golden 做过变异验证: 改动任意一个 hex 字符都必须让测试失败, 以防"空跑通过"。

### 6.9 位分配层（alloc, 逐函数移植完成, parity oracle 待接入）

参考文件与 Rust 模块一一对应, 每个公开函数头部都写明了 Python 锚点, 由 w_closure2.py 统计:

| 参考 | Rust | 关键语义 |
| --- | --- | --- |
| native_quantizer.py | alloc/quantizer.rs | 码长 16/32/64/128, cut=f32(mult*threshold), 越界 ±2^31 报错, round-ties-even 截到 i16 |
| native_score.py | alloc/score.rs | 9 行权重表按 mode 阈值求和选行; flag42 先做 16 位回绕再分档 |
| native_wl_cost.py | alloc/wl_cost.rs | 4 行码长表取最小值, lengths() 的 extra 只在非空段加成 |
| native_zero_reduce.py | alloc/zero.rs | cost_index.bin 拆两半 15 项且 [0]=0, 清零按 both 标志决定单/双声道 |
| native_budget_priority.py | alloc/priority.rs | Shell 间隙 1,4,13,..., 稳定降序返回 (values, indices) |
| native_cost.py | alloc/cost.rs | 地址 0x2a9c10+24*(7*(mapping[..]+8*family)+wl), select 取 s16 最小 |
| native_initial.py | alloc/initial.rs | initial_threshold 分类限幅, wordlength_from_score = int(score+0.5) 后夹到 [1,limit] |
| native_budget_reduce.py | alloc/threshold.rs | 逐单元阈值下调并按 total 记录 steps, 缓存 320 格 |
| native_budget_pipeline.py | alloc/pipeline.rs | reduce_pipeline 串 zero 一遍, prepare_greedy_stereo 把 cache 合成 32 个 u16 对 |
| native_budget_schedule.py | alloc/schedule.rs | PASSES=7 / MAX_ATTEMPTS=20, order 来自 priorities+sort_priority, ch,j=divmod(idx,n) |

约束落实: 所有常量都来自 src/atrac3plus/encoder/tables.rs 烘入的 Blob / array
(cost_index.bin, cost_mapping.bin, quant_scale.bin, quant_threshold.bin,
score_tables.bin, initial_tables.bin, iterative_tables.bin 等), 运行时不读 .bin/.json;
cache 用 Vec<i64> 显式模拟 Python 的 320 格 list, 位宽与回绕按 writer::bits::s16 对齐。

尚未完成: 本层还没有独立的 golden transcript(计划在 tests/plus_alloc_g.rs,
输入由 FrontSpectralR81 在 tests/data/plus_decode/<rate>/dec.pcm 上现推),
因此"编译通过 + 语义逐行对齐"是当前证据, 位级 oracle 在下一步补。

## 8. 数值精度

LP2 / LP4 走的是 x87 80 位路径, 已有 src/f80.rs 软件模拟与 src/x87asm.rs 内联路径。
3plus 参考实现走的是 SSE f32 观测路径, 两者不能互相套用:

- 不能拿 LP2/LP4 的 f80 结果当 3plus 的期望值, 反之亦然。
- atan_candidate.py 用 Decimal + Fraction + lru_cache 精确求值, Rust 侧必须用整数/有理数
  精确实现或查表, 用 f64 近似会破坏 bit-exact。
- FFT 蝶形系数来自 butterfly_coeff.bin / rotation_*.bin, 需要连同缩放一起烘表,
  舍入模式与截断位置必须按参考逐步对齐, 不能"差不多精度"。

## 9. 建议的分阶段移植顺序

每阶段都要求新增一个 parity 测试并且不改动既有 866 行 framing golden:

1. 常量层: 几何 / 窗口 / 旋转 / 码长表 -> tests/plus_tables_parity.rs
2. 位流: native_bitreader.py + native_parser.py + native_frame_tail.py -> plus_bitstream_parity.rs
3. FFT 与频谱: native_short_fft128（已完成）+ native_spectrum（已完成，见 6.6） -> plus_dsp_spectral.rs
4. 前端链: stereo_front_r78 -> front_gain_r79/r80 -> gain_scheduler_r80 ->
   front_mdct_r80 -> front_spectral_r81（频谱叶子已移植，见 6.6） -> front_seed_r82 -> plus_front_parity.rs
5. 分配与后端: native_seed_budget / wl_cost / budget_connected / post_connected /
   native_gain -> plus_backend_parity.rs
6. 端到端: 10 档码率逐帧 bit-exact -> tests/plus_encode_parity.rs（与 metadata_m1 的
   e2e.oma / e2e.pcm 对齐）

在 DSP 完成之前, CLI 的 --plus 编码路径会跑完调度与容器层, 然后返回一条中文提示并退出码 1
（见 src/main.rs::plus_error）, 不会写出半成品文件。解码方向已经 10 档全档 bit-exact 可用。
