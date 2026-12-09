# atrac3 (Rust)

[English](README.md) | **中文**

一个自包含的 Rust 命令行工具：单个可执行文件里同时提供 ATRAC1 的**解码**与
ATRAC3 / ATRAC3plus 变换音频的**编码与解码**，并覆盖 OMA / EA3 的标签与封面读写。
所有输出与冻结的官方输出在**逐字节 (bit-1:1)** 层面完全一致。

| Profile | 家族 | 帧字节 | 说明 |
|---------|------|--------|------|
| `SP` | ATRAC1 | 212 / 声道 | 每声道 512 样本，两级合成 QMF（仅解码） |
| `LP2` | ATRAC3 | 384 | 每声道 1024 样本，约 132 kbps |
| `LP4` | ATRAC3 | 192 | 每声道 1024 样本，约 66 kbps，联合立体声 |
| `3plus` | ATRAC3plus | 192–2048 | 每声道 2048 样本，10 档 32–352 kbps |

这是对冻结参考实现的 **1:1 数值移植**。每一步浮点运算都复现参考的精确精度与运算
顺序：LP2 / LP4 编码器复现 x87 长双精度语义（`src/f80.rs`，PC=53），ATRAC3plus 编
解码器走冻结参考的 SSE 单精度 (`f32`) 路径，两条数值路径严格隔离，互不复用浮点
原语。系数表用三种方式产生，且都逐位验证与参考一致：凡有闭式定义的用 `const fn`
在编译期算出（`build_band_edges` 33 个频带边界、`build_gain_bits` 16 档增益阶码、
`build_nat_weights` 联合编码权重），DSP 内核用**精确 IEEE-754 位模式常量**，其余
真·从二进制镜像提取的设计常量用**紧凑的源码内数值数组**（`src/tables.rs`、
`src/tables2.rs`、`src/atrac3plus/tables.rs`、`src/atrac3plus/encoder/tables.rs`）。
SP / LP2 / LP4 解码器逐字合并自冻结参考 crate `atrac_decoder`，只重写了模块路径。
**无二进制资产、无第三方依赖**：运行时不读取任何 `.bin` / `.asm` / `.py` 参数文件，
也不调用 Python。

LP2 与 LP4 复用同一套编码内核（位流、语法、量化、比特分配、增益、模式决策、
MDCT/窗口、WAV 解析、EA3 封装、进度条、SHA-256），只有码率档位不同；ATRAC3plus
的编码器与解码器共用一套比特平面 / 增益 / 音谱 / 音调内核，并复用同样的 WAV 解析、
EA3 封装、进度条与 SHA-256。

## 构建

```
cargo build --release
```

产物 `target/release/atrac3.exe`（唯一 exe，约 2.1 MB，零依赖）。
`--release` 是必需的：debug 构建慢一个数量级。

## 用法

```
atrac3 [选项] <输入.wav> [输出.oma]
atrac3 [选项] --stdin -o <输出.oma>   < 输入.wav
atrac3 --decode <输入> [输出.wav]
atrac3 --decode <输入> -                     PCM WAV 写到标准输出
atrac3 --decode - - < 输入.oma               stdin -> stdout 纯管道
atrac3 --decode <输入> --stdout | mpv -
atrac3 --inspect <输入.oma>
atrac3 --edit <输入.oma> [-o <副本.oma>] --tag title=x --cover cover.jpg
atrac3 --strip <输入.oma> -o <裸音频.oma>
atrac3 --extract-cover <输入.oma> -o <封面图> [--index N]
atrac3 --compare <A.oma> <B.oma>
atrac3 --plus 256 --content-id <40位十六进制> <输入.wav> [输出.oma]
```

```
atrac3.exe song06.wav -o out_lp2.oma            REM LP2 132 kbps（默认档位）
atrac3.exe --lp4 song06.wav -o out_lp4.oma      REM LP4 66 kbps
atrac3.exe --plus 256 --content-id 0123456789abcdef0123456789abcdef01234567 song06.wav out.oma
atrac3.exe --decode out.oma out.wav             REM 容器/编解码器/码率全部自动识别
atrac3.exe --lp4 -q --stdin -o out_lp4.oma      < song06.wav
```

输入要求：**立体声 / 44100 Hz / PCM 16 bit WAV**。编码以 4096 字节源块流式处理，
内存恒定，输出原子替换（先写临时文件再改名）。默认输出**只含 96 字节 EA3 头与音频
帧**，不写标签、封面图片或 ReplayGain。

`--stdin`（等价于输入路径写 `-`）把标准输入整体落盘到一个自动清理的临时 WAV，之后
与文件模式走同一条编码管线，因此产物与直接传文件名**逐字节相同**（4 条整曲已验证）。
### 编码选项

| 选项 | 说明 |
| --- | --- |
| `--lp2` / `--lp4` | 选择 ATRAC3 档位，默认 `--lp2` |
| `--plus <kbps>` | ATRAC3plus 编码，10 档 32 / 48 / 64 / 96 / 128 / 160 / 192 / 256 / 320 / 352 |
| `--content-id <40hex>` | 3plus 输出的 20 字节内容标识（与 `--minimal-header` 二选一） |
| `--minimal-header` | 3plus 用全零内容标识，仅供诊断；foobar2000 转换时用这个 |
| `--max-blocks <N>` | 只编码前 N 个 1024 采样源块（调试用） |
| `-o, --output <路径>` | 输出文件，默认与输入同名、扩展名换成 `.oma` |
| `--stdin` | 从标准输入读 WAV（输入路径写 `-` 等效），必须显式给输出文件 |
| `--no-clobber` | 输出文件已存在时不覆盖 |

> `-b N` / `--max-blocks N` 是「读入整曲后在第 N 个块截断」，与「直接把一段短 WAV 当
> 完整输入」走的是不同收尾路径（后者会补齐结尾静音帧），两者输出帧数不同。Python
> 参考行为相同，两条路径分别有 golden 覆盖。

### 解码选项

| 选项 | 说明 |
| --- | --- |
| `--decode, -d` | 解码 ATRAC3plus / LP2 / LP4 / SP → PCM WAV，码率自动识别 |
| `--format <auto\|oma\|riff\|aea\|raw>` | 强制容器格式，默认 `auto` 按魔数识别 |
| `--sp` | 按 ATRAC1 / SP 解码裸码流 |
| `--sp-tail-zero` | 与 `--sp` 合用：追加全零尾帧，补齐末帧延迟 |
| `--input-channels <1\|2>` / `--output-channels <1\|2>` | SP 裸码流的声道数 / 输出声道数（默认 2 / 2） |
| `--stdout` | 解码结果写标准输出（输出路径或位置参数写 `-` 等效）：WAV 头先行、逐批 flush；输入与输出可同时为 `-` |
| `--raw-pcm` | 输出裸 PCM 而不是 WAV |

### OMA 查看与元数据工具

| 选项 | 说明 |
| --- | --- |
| `--inspect` | 只查看 OMA 的容器与元数据，不写任何文件 |
| `--edit` | 就地改标签 / 封面，不重编码（音频载荷逐字节不变）。默认就地原子替换；给 `-o` 或第二个位置参数则写副本；`--in-place` 显式声明就地 |
| `--strip` | 剥掉整个标签块，只输出裸 EA3 音频流（含 96 字节音频头） |
| `--extract-cover` | 导出内嵌封面为独立图片，`--index N` 选第几张（默认 0） |
| `--compare A B` | 只比对两个 `.oma` 的音频载荷；一致退出 0，不一致退出 2 |

### 元数据写入（默认全部关闭）

| 选项 | 说明 |
| --- | --- |
| `--no-metadata` | 强制忽略下列所有元数据选项 |
| `-t, --tag K=V` | 设置文本字段（`title` / `artist` / `album` / `track` … 或原始帧 ID） |
| `--remove-tag K` | 删除文本字段（等价写法 `--delete-tag K`） |
| `--cover <路径>` | 写入封面图片（JPEG / PNG）；封面写不进目标容器时只警告不失败（见下文） |
| `--remove-cover` | 删除全部封面图片 |
| `--metadata-from <F>` | 从 FLAC / 带标签 `.oma` / 裸 ID3v2.3 文件导入标签（RIFF/WAV 亦可，见下方说明） |
| `--clear-metadata` | 先清空原有标签，再应用以上操作 |
| `--keep-tags` | 编码: 把输入 WAV 的标签带进 `.oma`；解码: 把 `.oma` 标签写进输出 WAV 的 `id3 ` 旁挂块（两者默认关闭 —— 参考实现的输出就是无标签的） |
| `--tag-policy <P>` | `auto`（默认）/ `reference` / `lenient`，见下方说明 |
| `--strict-tags` | 标签 / 封面写入失败时返回非零退出码（编码与 `--edit` 均可用；默认只警告，因为音频本身已经完整落盘） |

`--metadata-from` 除参考前端认识的三种容器外，也接受 RIFF/WAVE: WAV 里的内嵌 `id3 `
块（ID3v2.2 / 2.3 / 2.4 入站时归一化）与 `LIST/INFO`（`INAM`/`IART`/`IPRD` …）都会被读出，
标签在 `data` 前后都算。参考嗅探路径保持不动，因此那三种源的可接受集合不变: `fLaC`、
带标签的 `.oma`、以及第 4-6 字节为 `03 00 00` 的裸 ID3v2.3。仍不支持 ID3v1、APEv2、
MP4 `udta`；**裸标签文件仍然只吃 ID3v2.3** —— 版本归一化只发生在 WAV 内部，上述容器
仍需把 `id3 ` 块正文切成 `tags.id3` 再喂进去。

`--tag-policy reference` 逐字节复现参考白名单；`lenient` 把文本 / URL / 封面整族原样
透传，进不了的逐条报告而不是静默丢弃；`auto`（命令行默认）对三种老容器取 `reference`，
对其余容器取 `lenient`。

编码与元数据是两段式: 先落 `.oma`，之后才写标签。音频已完整落盘时标签路径写错只警告
并退出 0（昂贵的那一步已经成功），`--strict-tags` 恢复非零退出；输出文件本身写失败始终致命。
脚本判据请用退出码加 `输出 SHA256`，不是"输出文件存在"。完整映射规则见
`docs/metadata_m1_analysis.md` §10-§13。

封面是尽力而为的附加项，任何情况下都不该让一次已经跑完的转换失败。源文件里那张图片如果本身
不合容器要求（最常见的是 FLAC 的 `PICTURE` 块里塞了 GIF / BMP），只丢掉这一张坏图，文本标签
和其余好图照常写入；RIFF/WAV 里的 `id3 ` 块同理只跳过坏的那条 `APIC`。判定用的还是参考实现
自己那套 JPEG / PNG 签名校验，不是另外放宽了一层。解码到 WAV 反过来宽松: `id3 ` 旁挂块什么
图片格式都收（GIF 也放），不做格式过滤。`atrac1` / `.aea` 的容器结构里没有封面区，任何情况
下都不会尝试写封面，只提示一句。想恢复「写不进去就报错」请加 `--strict-tags`，编码、`--edit`、
`--strip` 三条路径都接受这个参数，但真正会写标签的只有前两条；`--strip` 只输出裸音频，
本来就不写标签，加了也没有东西可改。

### 进度与退出码

| 选项 | 说明 |
| --- | --- |
| `--progress <bar\|percent\|off>` | `bar` 控制台进度条（默认，仅当 stdout 是终端）；`percent` 逐行 `Progress: NN%`；`off` 完全静默。管道 / foobar2000 调用时自动切到 `percent` |
| `-q, --quiet` | 关闭进度显示（等价 `--progress off`） |
| `-h, --help` / `-V, --version` | 帮助 / 版本 |

转换期间显示进度条与完成百分比：

```
[LP4] 编码 [###########################] 100.0%  (12055/12055)  402.3 blk/s  ETA 00:00:00  frames=12054
--------------------------------------------------------
完成 LP4   状态 ENCODED_FULL_UNVERIFIED
Bitrate: 66 kbps
编码帧 12054   联合帧 192 字节
第二声道 正常 11874   直通 165   低预算早退 15
输出 2314464 字节   增益组 16551   音调组 5243
输出 SHA256  19417c0b6e94f1be20081385891964204f6300a6d5e5685d8a01959d681cdc5a
耗时 00:00:29   平均 402.2 blk/s   100.0%
```

当 stdout 不是控制台（管道、重定向、被 foobar2000 之类的外层程序调用）时自动改用
**百分比行**渲染：每满一个整数百分点往 stdout 写一行，严格递增并以 `100%` 收尾，
这正是 lame / flac / oggenc 的通用约定，外层程序按行读 stdout 即可取到进度。

```
Progress: 1%
Progress: 2%
...
Progress: 100%
```

进度条只写 stderr，百分比行只写 stdout，两者互斥，因此外层程序只需读 stdout；汇总
信息（含 `Bitrate:` 一行）始终写在 stdout。唯一例外是解码结果写到 stdout（`--decode --stdout`、`-o -` 或位置参数 `-`，含输入输出同时为 `-`）：此时
stdout 只属于 PCM，横幅、进度、摘要与 `PCM SHA256` 一律改道 stderr；加 `-q` 则 stderr 完全静默。进度渲染属于
命令行表现层，Python 参考实现中没有对应模块。
## 解码与播放

解码路径与编码器对称，覆盖全部四条码流：**ATRAC3plus 全 10 档、ATRAC3 LP2 / LP4、
SP**。容器自动识别 EA3/OMA、RIFF/WAVE（`wFormatTag` 0x0270 ATRAC3、`0xFFFE`
extensible ATRAC3plus）、AEA 与裸码流，扩展名只作路由用（实测 `x.oma3`
与 `x.oma` 解码结果逐字节相同）。输出默认 PCM16 WAV，`--raw-pcm` 改为裸 PCM。

```
atrac3.exe --decode out.oma out.wav
atrac3.exe --decode stream.bin --sp --sp-tail-zero --raw-pcm -o out.pcm
atrac3.exe --decode song.oma --stdout | mpv -
atrac3.exe --decode song.oma -        | mpv -
atrac3.exe --decode - - < song.oma   | mpv -
atrac3.exe --decode song.aea  --stdout | ffplay -nodisp -autoexit -
atrac3.exe --decode song.oma -o -     | vlc -
```

解码同样带进度条与完成百分比，完成后输出摘要：

```
[LP4] 解码 [############################] 100.0%  (3/3)  4847.3 blk/s  ETA 00:00:00  66 kbps
--------------------------------------------------------
完成 LP4 66 kbps 解码
压缩帧 3 (192 字节/帧)   音频时长 00:00:00
PCM 8192 字节 · 2 声道
耗时 00:00:00   平均 4610.4 fps   100.0%
PCM SHA256   d7ec8a0d0264a4f316cd378a25087e5e2f852b35be45c74b134cc2d873a555be
```

PCM 长度按帧数推算：LP2 / LP4 `(帧数-1) × 1024 × 2 声道 × 2 字节`，ATRAC3plus
`(帧数-1) × 8192 - 368 × 4`，SP `(帧数 + tail_zero - 1) × 512 × 输出声道 × 2 字节`。

### 直接播放到声音设备

本 crate 声明**零依赖**（`[dependencies]` 为空），因此不自带播放器，也不直接打开
声卡。推荐把解码结果管道给播放器，mpv / ffplay / vlc 都支持从 stdin 读 WAV。
这条路径上 stdout 字节流**只有一个 44 字节 RIFF 头加 PCM**，横幅、进度条、摘要与
`PCM SHA256` 全部自动改写 stderr，播放器不会把文案当成音频解析。只看声音不想看日志
就加 `-q`（此时 stderr 也静默）。Windows 上做管道/重定向请用 **cmd**，PowerShell 的
`>` / `Out-File` 会破坏二进制数据。

## 配合 foobar2000 转换

`Preferences → Conversion → Output Formats → Add New`，Type 选 `Custom`：

| 字段 | LP2 | LP4 |
| --- | --- | --- |
| Encoder | `Custom` | `Custom` |
| Encoder file | `atrac3.exe`（建议写绝对路径） | 同左 |
| Extension | `oma` | `oma` |
| Parameters | `--lp2 --stdin -o %d` | `--lp4 --stdin -o %d` |
| Format is | `lossy` | `lossy` |
| Highest BPS mode supported | `16-bit` | `16-bit` |
| Encoder name | `atrac3_lp2`（显示名，随意） | `atrac3_lp4`（显示名，随意） |
| Bitrate (kbps) | `132` | `66` |

ATRAC3plus 只需换档，并且**必须**带上 `--minimal-header`（或显式 `--content-id`），
否则编码器会拒绝写 EA3 头并以退出码 1 结束：
`"D:\...\atrac3.exe" --plus 256 --minimal-header --stdin -o %d`，Extension 仍为
`oma`，Bitrate 填实际档位（例如 `256`）。

![foobar2000 转换设置：ATRAC3plus 352 档的 Custom 预设](docs/images/foobar2000-encode.jpg)

上图就是实测在用的 ATRAC3plus 352 预设：`Encoder file` 填 `atrac3.exe`，`Parameters`
里的 `--minimal-header` 是 3plus 写 EA3 头的必需项，`Bitrate (kbps)` 填 `352`，
`Format is` 选 `lossy`，`Highest BPS mode supported` 选 `16-bit`。截图里还留着 `-q`，
按下面进度条的说明建议去掉。

命令行里**故意不写 `%s`**：foobar2000 见没有文件占位符就用管道把解码后的 PCM 直接
喂给编码器，于是任意源格式（FLAC / APE / MP3 / WAV…）自动变成「解码 → PCM → 编码
器」，不需要自己造临时 WAV。代价是**管道里只有 PCM，没有标签通道**，所以这种模式下
`--keep-tags` 是个干净的空操作（程序会先探测输入有没有标签，探到就写、探不到就自己关掉
开关），不是 bug，是没有信息来源。

`Other` 页的 `Transfer metadata (tags)` / `Transfer attached pictures` 是 foobar2000
在编码器**退出之后**自己往输出文件里写 ID3 / APE 和封面，它并不认识 EA3 容器，于是报
`An error occurred while transferring attached pictures (Unsupported file format) :
"...\xxx.oma"` 并把这次转换记成 major problem。注意报错对象是输出的 `.oma`、措辞是
`while transferring`：转码本身已经成功、文件也完整写出来了，失败的是 foobar2000 的收尾
动作，编码器无从干预。请在 `Other` 页取消 `Transfer metadata (tags)`、
`Transfer attached pictures`、`Transfer ReplayGain info` 三项，报错随即消失。

想把标签真正写进 `.oma`（走本程序自己的 EA3 标签区），有两条可靠路子：

1. 文件模式：`"D:\...\atrac3.exe" --lp2 %s %d --keep-tags`。foobar2000 先写一个临时 WAV
   再把路径交给我们，`--keep-tags` 从这个 WAV 读 `id3 ` / `LIST/INFO`。foobar2000 会不会
   把源标签塞进那个临时 WAV 不属于它的公开契约，以实测为准。
2. 转换后补写（结果确定）：`atrac3.exe --edit 输出.oma --metadata-from 源文件.flac`，
   FLAC / 带标签 `.oma` / ID3v2.3 / WAV 都能当标签来源，封面一并带过去，对整个输出目录
   批处理即可。

**进度条：管道模式下不要加 `-q`。** 标准输入被重定向时本编码器自动改用百分比协议，
向 stdout 每 1% 输出一行 `Progress: NN%`（末尾摘要另给 `Bitrate: NN kbps`），
foobar2000 直接读取它来画进度。加了 `-q` 后 stdout 与 stderr 都是 0 字节，
foobar2000 拿不到任何百分比，进度条就会消失或卡住——实测加不加 `-q` 写出的 `.oma`
逐字节相同，所以 `-q` 只会丢掉进度可见性，换不到任何速度或音质。
`--stdin` 会先把整段 PCM 落盘再编码，foobar2000 自己的「已推送字节」比例会先冲到
接近 100% 再停住，因此百分比行才是准确的那一路。要在转换后的列表里看到 OMA 的
时长/码率，需要装 `foo_input_ffmpeg`；Conversion 对话框里的 Bitrate (kbps) 字段是
静态填写，与编码器输出无关。

## 配合 foobar2000 播放（foo_input_exe 解码包装）

装组件 `Command-Line Decoder Wrapper (foo_input_exe)`（要求 foobar2000 1.6+），
`Preferences` 里搜 `command-line` 进入该页，Add New，五个字段照下表填：

| 字段 | 填法 |
| --- | --- |
| Format name | `atrac1, 3, 3plus`（列表里显示的名字，随意） |
| Decode command | `atrac3.exe --decode "%s" --stdout`（建议写绝对路径） |
| File type mask | `*.oma;*.aa3;*.at3;*.aea`，多个模式用 `;` 分隔 |
| Decoder output format | `WAV`（默认值，不要改） |
| Write tag types | 全部留空 |

![foobar2000 播放设置：foo_input_exe 的 Command-Line Decoder Setup](docs/images/foobar2000-decode.jpg)

命令里**故意不写 `%d`**：没有目标文件占位符时这个包装器就直接读程序的 stdout，正好
对上本解码器的 header-first 协议。好处是播放立刻开始；代价是拖动进度条要从头重解，
seek 偏慢。想让 seek 变快就改成写临时文件并去掉 `--stdout`：
`"D:\...\atrac3.exe" --decode "%s" "%d"`，此时先整段解完才出声，stdout 的
`Progress: NN%` 会被 foobar2000 读去做等待进度。

截图里的 mask 直接接管了 ATRAC 原生的几个扩展名 `*.oma;*.aa3;*.at3;*.aea`。若同时装了
`foo_input_ffmpeg` / FFmpeg Decoder Wrapper，`.oma` 会撞车、两个解码器抢同一扩展名，
此时改用私有扩展名最省事——转换预设的 Extension 填 `oma3`，这里 mask 填 `*.oma3`
即可；本解码器按 EA3/RIFF/AEA 魔数识别容器，不依赖扩展名。

两个常见坑：截图里命令只写了裸 `atrac3.exe`，这样必须把它所在目录加进该页底部的
`Additional decoder folders`（或加进 `PATH`），否则报
`Could not decode, program executable not found`，建议直接写绝对路径；`%s` 两侧建议
加引号，否则 `Op.6 .oma` 这类带空格的文件名会被拆成两个参数。标签写在 EA3 头里，而该包装器只读
ID3v1/v2 与 APEv2，所以列表中的曲名/时长仍需 `foo_input_ffmpeg`，或退回用文件名显示。

## 与参考的一致性验证

参考项目在本仓库之外，全程只读、未做任何修改，共三套冻结树（LP2、LP4、ATRAC3plus）。
下列 golden 由冻结代码离线生成，Rust 输出整文件 SHA-256 相同。3plus 的 golden 用节选输入
控制仓库体积，整曲与长跑结果单独记录在下面的表里。

参考项目里有若干模块与标识符的拼写带厂商名称。本 crate 不复现这些标识：一律记作
`ref_<原名尾部>`，尾部一字不改，因此映射是机械且一一对应的，本 crate 里的任意符号
仍可回溯到冻结源码。

golden 数据集（`tests/data/`，约 139 MB 参考转写记录与输入节选）与产出它的
`tools/golden/` 生成器只保留在内部仓库；公开仓库分发 crate 源码、常量表生成器、
出处审计工具、文档与自包含测试，因此公开仓库的新克隆能跑的是 5 个自包含测试组。
下面这些表全部由验证环境里的完整测试集产出。

| 用例 | 输出 | 结果（整文件 SHA-256） |
| --- | --- | --- |
| LP2 song06 全曲 | 12054 帧 / 4628832 B | `c2fa8615…635f01cc` 一致，且与参考自带 `testwav\song06.oma` 逐字节相同 |
| LP2 song07 全曲 | 12367 帧 / 4749024 B | `190dd576…66ee3c9a` 一致 |
| LP4 song06 全曲 | 12054 帧 / 2314464 B | `19417c0b…681cdc5a` 一致（15 个低预算早退帧） |
| LP4 song07 全曲 | 12367 帧 / 2374560 B | `d1e69f8f…325410f` 一致（58 个低预算早退帧） |
| LP2/LP4 全曲 `--stdin` 管道 | 同上 4 条 | 与文件模式逐字节相同（4 条整曲 SHA-256 一致） |
| LP2 song06 前缀 | 4000 / 200 / 100 / 8 帧 | 一致 |
| LP2 合成 80 块立体声 | 80 帧 | 一致（整文件 + 载荷） |
| LP4 song06 前缀 | 1200 帧 | `9fba984f…aa10676e` 一致（含低预算早退帧 941/1008/1009） |
| LP4 song06 前缀 | 200 帧 | `109c32ef…2884f74a` 一致 |
| LP4 song06 前缀 | 64 帧 | 一致（走 Finalize 零块 = 0 分支） |
| LP4 song07 前缀 | 1000 帧 | `a1659fee…eb318b52` 一致 |
| LP4 合成 80 块立体声 | 80 帧 | 一致（整文件 + 载荷） |

> 标注「全曲」的 4 行来自一次性整曲复验：整曲 PCM 与参考自带的 `.oma` 都在仓库之外，
> 复验用的就是上面构建出的同一枚 release exe。仓库内的自动化 golden 用 20 秒节选
> （864 帧）和整块边界节选（63 帧）以控制体积，两者走的是同一条编码管线。

### ATRAC3plus

| 用例 | 覆盖 | 结果 |
| --- | --- | --- |
| 帧级中间层 | 位平面 / 增益 / 音谱 / 音调 / 状态机 / 合成窗 / 封装（34 个 `plus_*.rs`） | 与冻结参考项目逐值一致 |
| 端到端编码 | 10 档 32–352 kbps | `tests/data/plus_e2e/atrac3plus_*.bin` 逐字节一致 |
| 长跑 2 MiB 真实录音 | 352 与 128 kbps，各 258 帧 | 帧数与 SHA-256 同 `tests/data/plus_e2e_long/digest.txt` |
| 长跑 1 MiB 真实录音 | 352 kbps，132 帧 | 同上，额外覆盖长输入的收尾批次 |
| 尾料与中间层 | 长 64/192/352、中 48/128、尾 32/128/352 | 非整块收尾逐字节一致 |
| 解码 | 10 档 | `DecodeStream` 复现 `plus_decode/<rate>/dec.pcm` 全部字节，含分批喂入 |
| 解码整曲 | 352 kbps 真实录音 | 49371756 B，`4999248e…620604b9`，`--decode --stdout` 与写文件逐字节相同 |

### SP / LP2 / LP4 解码

| 用例 | 覆盖 | 结果 |
| --- | --- | --- |
| LP2 / LP4 控制流 | `tests/data/decoder_ref/lp{2,4}_control.oma` | PCM 与 `*.ref.pcm` 逐字节相同 |
| SP 裸码流 | `sp_sine.raw` + `--sp-tail-zero` | PCM 与 `*.ref.pcm` 逐字节相同 |
| 合并后命令行 | 容器识别、`--raw-pcm`、`--stdout` header-first、进度协议 | `tests/cli_decode_parity.rs`、`tests/decoder_parity.rs` |

### OMA 元数据

| 用例 | 覆盖 | 结果 |
| --- | --- | --- |
| `atrac_metadata.py` 契约 | 205 个 golden 用例 | `tests/metadata_parity.rs` 逐字节一致 |
| M1 补充接口 | 216 个 golden 用例，12 个 profile（10 档 3plus + LP2 + LP4） | `tests/metadata_m1_parity.rs` 逐字节一致，覆盖 edit / extract-cover / strip / compare / inspect |

自动化测试（49 个测试组 / 167 项，全部通过；其中 5 组自包含，在不带 golden 数据集
的公开仓库里也能直接运行）：

```
cargo test --release
```

`tests/*_parity.rs` 校验中间层（x87 浮点语义、MDCT、模式决策、量化、比特分配阶段）与
参考逐值一致；`tests/e2e_profiles.rs` 在临时目录合成确定性 WAV，对两个档位做完整端到
端比对，并检查 EA3 容器头、前缀模式与输入校验；`tests/e2e_real_audio.rs` 用真实录音的
20 秒节选（864 帧）与整块边界节选（63 帧）做端到端比对。3plus 的 `tests/plus_*.rs`
逐值校验增益、音调、频谱、状态机与合成窗，并覆盖 10 档端到端编码、解码与非整块收尾。
`tests/cli_stdin_parity.rs` 以子进程驱动 exe，验证 LP2 / LP4 / 3plus 的管道输入与文件
模式产物逐字节相同，且百分比行严格递增并以 100% 收尾。

全曲速度参考（4:39 立体声）：LP2 约 1150 blk/s，LP4 约 850 blk/s，单曲 12–14 秒。

## 常量出处与复现

每一张表都必须能在冻结参考里找到出处，不允许为了让输出一致而写死数值。`tools/` 下的
生成脚本只读冻结参考，导出 Rust 常量并生成对照 golden；脚本头注明它读取的参考目录与
文件。

```
python tools/verify_provenance.py --scope --goldens   # --goldens 需要 tools/golden/
```

- `tools/gen_*.py`：常量表生成器，输出 `src/tables.rs`、`src/tables2.rs`、
  `src/atrac3plus/tables.rs`、`src/atrac3plus/encoder/tables.rs`。
- `tools/golden/`：中间层与元数据 golden 生成器，全部只 `import` 冻结代码。它们要读
  私有参考转写记录与私有输入语料，因此只保留在内部仓库里。
- `tools/plus_data_scope.json`：ATRAC3plus 编码器实际引用的参考数据清单，`--scope`
  用它确认没有读到清单之外的数据。
- 细节见 `tools/README.md`。

## 目录结构

```
src/
  main.rs         命令行解析、进度协议、原子输出、header-first
  cli_plus.rs     ATRAC3plus 档位表与参数校验
  coordinator.rs  LP2/LP4 编码调度（模式决策 → 量化 → 封装）
  worker.rs       4096 字节源块的流式管线
  lp2.rs lp4.rs   两个档位的入口与档位常量
  bits.rs syntax.rs quantizer.rs allocator.rs bandimp.rs
  stage03.rs stage09.rs mode.rs gain.rs dsp.rs writer.rs
                  位流 / 语法 / 量化 / 比特分配 / 模式决策 / 增益 / DSP / 封装
  f80.rs x87asm.rs  x87 长双精度语义（PC=53）
  tables.rs tables2.rs  由 tools/gen_*.py 从冻结参考导出的设计常量表
  wav.rs bytes.rs sha256.rs progress.rs metadata.rs
                  WAV 解析 / 字节工具 / SHA-256 / 进度渲染 / OMA 元数据
  decode.rs       统一解码入口：容器与码率识别、批次、进度、header-first
  decoder/        SP + LP2/LP4 解码器（逐字合并自冻结 crate atrac_decoder）
    atrac1/       SP：频谱反量化、逆变换、合成 QMF、PCM、data
    atrac3/       LP2/LP4：容器、熵解码、FFT、后旋转、增益、
                  联合立体声、合成 QMF、PCM、DSP 常量、data
    gen.rs        闭式表生成器（逐位验证）
  atrac3plus/     ATRAC3plus 解码内核：比特平面、增益、音谱、音调、
                  逆变换、合成窗、EA3 流
    encoder/      ATRAC3plus 编码器：dsp / seed / alloc / post / writer / stream
tools/            常量表与 golden 生成器、出处审计工具
docs/             ATRAC3plus 编码器方案、实现状态、元数据接口分析
tests/            49 个测试组 / 167 项；golden 数据集 tests/data/ 只在内部仓库里分发
```

## 许可证

Copyright (c) 2026 Kurisu Chan.

基于 GNU 通用公共许可证 v3.0 或更新版本授权（[GPL-3.0-or-later](LICENSE)）。

特别声明：本项目代码特别以 Mozilla Public License 2.0 (MPL-2.0) 授权给 https://github.com/losses/rune 项目。
