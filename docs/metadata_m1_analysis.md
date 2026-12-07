# ATRAC3 / ATRAC3plus OMA 元数据写入接口分析

参考实现（三份完全一致，SHA256 AB260F75...226A88，15050 字节 / 272 行）:

- ATRAC3_LP2_R158_Metadata_M1/CURRENT_v1.0.6_R158/atrac_metadata.py
- ATRAC3_LP4_R31_Metadata_M1/**/atrac_metadata.py
- ATRAC3plus_R179_Metadata_M1/R179_final_audit/atrac_metadata.py
- 同目录 atrac_tool.py（8848 字节 / 127 行）是它的 CLI 外壳

Rust 实现全部集中在 src/metadata.rs（1099 行），CLI 外壳在 src/main.rs 与 src/cli_plus.rs。
参考项目文件冻结，本仓库不读取、不打包其中任何 .py/.bin/.json；本文档只是接口层面的对照说明。

## 1. 容器布局

    [ ea3 tag block ][ EA3 audio header 96 B ][ frame * N ]

- tag block 可选，缺失时 ea3_offset = 0，整个文件就是裸音频流。
- audio 字段定义是 raw[offset:]，即 tag 之后的全部字节；payload 才是 audio[96:]。
  两者分别对应 info() 的 audio_sha256 与 payload_sha256，混用会导致比对错位一整个头块。
- 裸音频头实测 12 字节: 45 41 33 01 00 60 ff ff 00 00 00 00。
  末尾 4 字节是 reference COM 元数据指针，参考实现原样保留，从不重写。
- frames = (len(audio) - 96) // frame_bytes，向下取整，尾部零头不计入帧数。

## 2. tag block 的二进制形态

头部固定 10 字节: b'ea3\x03\x00\x00' + 4 字节 syncsafe 长度，之后是帧区，尾部补 NUL。

- syncsafe: 每字节仅 7 位有效，因此上限是 MAX_TAG = 0x0fff_ffff（约 256 MiB）。
  Rust 侧 sync_encode 对越界/负数返回 Err，sync_decode 遇到任一字节 >= 0x80 直接报错，
  与 Python 的 ValueError 语义一致。
- 帧 = ID(4 ASCII) + 长度(4 字节大端, 非 syncsafe) + flags(2 字节) + data。
  这一点和 ID3v2.4 的帧长度一致，但整个块的前缀换成 ea3\x03，别处不要再套 ID3 逻辑。
- 帧 ID 必须匹配 [A-Z0-9]{4}，否则 parse_prefix 判定该块不是标签并回退为裸流。

### padding 规则（决定输出文件大小）

    total = max(3072, ((len(body) + 10 + 1023) // 1024) * 1024)   # Padding::Native
    total = len(body) + 10                                          # Padding::None

reference 策略按 1 KiB 向上取整且不低于 3072 字节。实测 LP2 清标签后 3936 B、LP4 2400 B、
3plus/32 档 1248 B、3plus/352 档 12384 B，都能由这条公式反推，是校验 padding 的快捷手段。

### 两条重要不变量

1. 帧集合与解析时完全相同 => serialize 原样返回 original 字节，一个 bit 都不动。
   因此 "读取后再写回" 是幂等的，不会因为 padding 重算而改变文件。
2. 帧集合为空 => serialize 返回空 => 输出退化为纯音频流。
   证据: metadata_m1_evidence/<rate>/apply/<p>/clear 与 strip/<p>/edited 逐字节相同。
   这也是 --clear-metadata 与 --strip 语义等价的场景，不要在 Rust 侧特殊分支。
## 3. 函数级映射（Python -> Rust）

| 参考 atrac_metadata.py | Rust src/metadata.rs | 说明 |
| --- | --- | --- |
| sync_encode / sync_decode | sync_encode / sync_decode | 7-bit 安全整数, 双向校验 |
| _decode_text / _split_encoded | decode_text / split_encoded | 编码字节 0/1/2/3 -> latin1 / UTF-16 带 BOM / UTF-16BE / UTF-8（仅读） |
| class Frame | Frame + new / with_flags / serialize / text | flags 原样保留, 不参与计算 |
| text_frame(id, value) | text_frame | 统一写 encoding=2 (UTF-16BE, 无 BOM) |
| _check_picture | check_picture | 只接受真 JPEG(SOI) / 真 PNG(IEND) |
| class Picture | Picture + to_frame / from_frame / from_bytes / from_file | APIC 编解码 |
| Tag.set_text / replace | Tag::set_text / replace | None 值即删除 |
| Tag.pictures / set_picture / remove_pictures | 同名方法 | APIC 增删查 |
| Tag.serialize(padding=Native) | Tag::serialize(Padding) | padding 与幂等规则见上 |
| Tag.info / OMA.info | Tag::info / Oma::info | inspect 的 JSON 数据结构 |
| parse_prefix | parse_prefix | 返回 (Tag, offset) |
| class OMA | Oma (tag / audio / codec / frame_bytes) | parse / serialize / frames / info |
| _flac_picture | flac_picture | FLAC METADATA_BLOCK_PICTURE -> Picture |
| load_source_tag | load_source_tag / load_source_tag_bytes | FLAC / OMA / ID3v2.3 三入口 |
| apply_metadata(...) | apply_ops(raw, ApplyOptions) | 唯一的写路径 |
| atomic_write | atomic_write | mkdir + temp + fsync + rename |

错误类型: Python 抛 ValueError / TypeError，Rust 用 MetaResult<T> = Result<T, String>，
消息文本保持一致（例如 picture index out of range），CLI 直接透传给 stderr。

## 4. 文本帧写入

TEXT_FIELDS 把友好键映射到帧 ID（title->TIT2, artist->TPE1, album->TALB,
albumartist->TPE2, track->TRCK, disc->TPOS, date/year->TYER, genre->TCON,
composer->TCOM, lyricist->TEXT, copyright->TCOP, publisher->TPUB, isrc->TSRC,
subtitle->TIT3, grouping->TIT1, bpm->TBPM, comment->COMM, lyrics->USLT），
也允许直接给 4 字符原始帧 ID。

- 写入统一 encoding=2（UTF-16BE, 无 BOM, 双字节 NUL 结尾），这是与 native 观测一致的最小写法。
  `text_frame` 硬编码首字节 `0x02`，任何 `--tag` 赋值都走这一条路，没有例外分支。
- 读取按帧内 encoding 字节解码，与 `decode_text` 一一对应:
  0 -> ISO-8859-1(latin1); 1 -> UTF-16 带 BOM（`FF FE` 小端 / `FE FF` 大端，空载荷即空串，
  缺 BOM 直接报 `UTF16 BOM required`）; 2 -> UTF-16BE 无 BOM;
  3 -> UTF-8，只为 `--inspect` 查看而接受，写入路径永不产出; 其余报 `unknown text encoding`。
- 标准对照: ID3v2.3 只定义 `$00` ISO-8859-1 与 `$01` UTF-16 带 BOM 两种文本编码，
  `$02` UTF-16BE 与 `$03` UTF-8 是 ID3v2.4 才引入的。所以 enc=2 在 ea3 私有块里是按 native
  观测扩出来的取值，读侧接受 enc=3 属于宽容读取，两者都不影响 golden 逐字节比对。
- COMM / USLT 是 "encoding + 3 字节语言 + 描述 + 内容"，split_encoded 负责按第一个
  分隔符切两段；直接当纯文本读会把描述拼进正文。
- set_text(key, None) 删除该 ID 的帧；未知 key 且不是 4 位大写 ID 时报错而不是静默忽略。

## 5. 封面图片写入接口

APIC data = encoding(1) + mime(ASCII, NUL 结尾) + picture type(1) + description
(按 encoding 编码, 以对应宽度的分隔符结尾) + 图片字节。

- check_picture 用魔数判类型: JPEG 需 FF D8 FF 开头，PNG 需签名 + IEND 段同时成立。
  只改扩展名不写合法魔数的文件会被拒绝，避免写出 foobar 认不出的 APIC。
- kind 默认 3（front cover）。set_picture 只替换同 kind 的旧图，其它 kind 保留，
  这与 remove_pictures(None) 全删 plain APIC 的行为是两回事。
- from_file 完全不看扩展名，直接把字节交给 from_bytes，mime 只由魔数决定。
  因此 `cover.jpg` 里装 PNG 会被写成 `image/png`，而扩展名与内容都错时才会被拒。
- 读取侧 pictures() 反解成 Picture，extract-cover 的 --index 越界 -> picture index
  out of range；--index 只影响导出，不影响序列化。

## 6. apply_ops 的固定执行顺序（顺序即语义）

    parse -> (clear? tag 置空) -> (source? 合并) -> tags -> (remove_cover?) -> (cover?)
          -> serialize(padding) -> 断言 audio 未变

- 顺序颠倒会得到不同结果: --cover 在 --remove-cover 之后才能既清旧图又装新图。
- source 合并只搬标准文本帧 + APIC + 无标志 TXXX；带 flags 的源帧直接报 flagged source frame，
  因为无法证明重写它不会破坏原始语义。目标文件自己的私有帧一律保留。
- 末尾断言 audio 逐字节不变，是 "改标签绝不重编码" 的硬保证，Rust 同样保留。
## 7. CLI 外壳映射（atrac_tool.py -> atrac3encoder.exe）

| Python 子命令 | Rust 选项 | 一致要点 |
| --- | --- | --- |
| inspect | --inspect | info() 的 6+ 字段, 文本/图片分组 |
| compare A B | --compare A B | 退出码 0 = payload_exact, 2 = 不同; 标签差异不参与 |
| extract-cover -o P [--index N] | --extract-cover ... --index | -o 必填; index 默认 0; in==out 拒绝 |
| strip -o P | --strip ... -o | 只写 audio 字段; out==in 报 use another output path |
| edit [-o P | --in-place] | --edit [-o P] | 两者恰好给一个, 默认就地原子替换 |
| encode --rate --content-id/--minimal-header | --plus ... | 见 atrac3plus_encoder_plan.md |
| decode | --decode | 仅 3plus, 码率自动识别 |

异常统一走 exit(1, "ERROR: ...")，Rust 侧对应中文一行错误 + 退出码 1。

## 8. 验证证据

- tests/metadata_m1_parity.rs: 12 个 profile（3plus 32/48/64/96/128/160/192/256/320/352 + LP2 + LP4）
  x 18 项操作 = 216 cases，golden 由 work/gen_md_m1_golden.py 生成到
  tests/data/metadata_m1/md_m1_golden.bin（magic MM1L, 2612226 字节）。
  kind 直方图 {1:72, 2:36, 5:36, 6:48, 8:24}，覆盖 original / python_tagged / native_updated /
  apply(clear,tags,cover,source,combo) / strip / extract / info。
- tests/metadata_parity.rs: tests/data/metadata/md_golden.bin（205 cases, magic MDG1）。
- e2e 抽查（本轮实测）: FLAC 标签导入 -> TIT2/TPE1/TALB/TRCK/TXXX 正确;
  cover.jpg 写入后 --extract-cover 导出文件与源图 SHA256 相同（0D4BD6AA...D1940CAC）;
  --tag/--cover 前后 --compare 始终退出 0，证明音频载荷未被触碰。

## 9. 已知陷阱

- metadata_m1_evidence/<rate>/python_tagged.oma 是手工构造的 tag（TIT2 含 U+2013 en dash,
  含 PRIV opaque 帧; 48/96/160/256/352 用 cover.png, 其余 cover.jpg），
  不能由 CLI 复现，只作为 bit-exact 输入 fixture；native_updated.oma != python_tagged.oma。
- APIC 尺寸实测分两族: 32/64/128/192/320 档 706 字节，48/96/160/256/352 档 82 字节，
  差别来自 fixture 用了不同图片，不是码率相关规则。
- --max-blocks 只截断输入 PCM，不影响标签路径。
- foobar2000 集成: 请在 Conversion 里取消勾选 "Transfer attached pictures"，
  否则 foobar 会尝试把封面以它自己的格式塞进 .oma 输出流并报
  "An error occurred while transferring attached pictures (Unsupported file format)"。
  本编码器默认不写标签也不写封面；需要封面时用
  "atrac3encoder.exe --stdin -o out.oma" 之后再 "atrac3encoder.exe --edit out.oma --cover cover.jpg"。

## 10. 标签源支持矩阵（--metadata-from）

`load_source_tag_bytes` 只嗅探字节流**偏移 0 的魔数**，不扫描容器内部，也从不看扩展名
（src/metadata.rs:863）。判定按下列顺序，第一条命中即返回:

| 源形态 | 嗅探条件 | 结果 |
| --- | --- | --- |
| FLAC | 前 4 字节 `fLaC` | 解析 VORBIS_COMMENT + METADATA_BLOCK_PICTURE，可用 |
| 带标签 OMA | 前 3 字节 `ea3` 或 `ID3` | 走 parse_prefix，可用 |
| 无标签裸 .oma | 前 3 字节 `EA3`（音频头魔数） | **静默返回空 Tag**，不报错也不导入任何东西 |
| 纯 ID3v2.3 | 前 3 字节 `ID3` 且第 4-6 字节恰为 `03 00 00` | 可用 |
| 其它一切 | — | `source tags supported for FLAC, OMA/EA3 and plain ID3v2.3 only` |

明确不作为标签源（全部落到最后一行报错）:

- RIFF/WAVE: 既不读内嵌 `id3 ` chunk，也不读 `LIST/INFO`（INAM/IART/IPRD…）。
  WAV 作**编码输入**完全支持，但它的标签在编码时被整体丢弃 —— `src/wav.rs:105` 的
  chunk 循环只登记 `fmt ` 与 `data`，遇到 `data` 即 break，其余 chunk 连正文都不读。
- ID3v1（尾部 128 B）、APEv2（尾部 `APETAGEX`）、MP4/M4A 的 `udta`。
- ID3v2.2 与 ID3v2.4: `parse_prefix` 要求第 4-6 字节恰为 `[03,00,00]`，否则报
  `only unflagged ea3/ID3 v2.3 supported; no unsynchronisation, extended header or v2.4`。
  拒 v2.4 不只是版本串问题 —— v2.4 帧长是 syncsafe，v2.3 帧长是普通大端
  （本实现沿用 v2.3 约定），混读会把帧边界算错，所以这里没有"顺手兼容"的余地。

不改代码的绕法: 把标签从源容器里切出来，作为**裸 ID3v2.3 文件**喂进去。
WAV 内嵌 `id3 ` chunk 时取该 chunk 正文另存为 `tags.id3`，再
`--edit out.oma --metadata-from tags.id3`。实测全帧字节保真、`payload_sha256` 不变，
`--metadata-from` 也接受这种没有容器外壳的裸标签文件。

## 11. 转换层的映射语义（问题最集中的一段）

参考实现面对的是自家设备写出的封闭标签，从来没有"异构标签源"这一层。
因此下面这些语义只能按代码现状理解，按直觉猜必然踩错:

1. **三条写入路径的编码策略不一致**。
   - `--metadata-from` 指向 ID3 / ea3: 帧**逐字节搬运**，保留源帧自己的 encoding 字节，
     源里 enc=0 与 enc=1 混着，输出标签里就还是混着的。
   - `--metadata-from` 指向 FLAC: 每个键都走 `set_text` -> `text_frame`，
     **一律归一化成 enc=2 UTF16BE**，源编码信息不回传。
   - `--tag K=V`: 同样归一化 enc=2 UTF16BE；COMM / USLT 前缀固定 `b"eng\0\0"`，
     即 `--tag comment=…` 的内容永远落在"描述为空、正文在第二段"的位置。
   同一个逻辑字段从 FLAC 来和从 ID3 来，落盘字节可以完全不同。
2. **合并有白名单，白名单之外静默丢弃**（`apply_ops`，src/metadata.rs:1004）。
   可搬运的只有: TEXT_FIELDS 的 18 个帧 ID（TIT2 TPE1 TALB TPE2 TRCK TPOS TYER TCON
   TCOM TEXT TCOP TPUB TSRC TIT3 TIT1 TBPM COMM USLT）、APIC、以及 `flags[1] == 0` 的 TXXX。
   其余源帧（TDRC / TDOR / TLEN / TENC / WXXX / PRIV / POPM / RVA2 / CHAP…）
   既不报错也不提示，直接不进目标文件。
3. **v2.4 的日期不会降级**: 参考只做 v2.3 帧，日期一律 TYER；v2.4 源的 TDRC
   不在白名单里，也不会自动转成 TYER，导入前需要调用方自己转。
4. **同 ID 多值按 ID 去重后处理**: 首帧走 `replace`（顶掉目标同 ID 旧帧），其余 append。
5. **带 flags 的源帧是硬错误**: 同 ID 组内任一帧 `flags != [0,0]` 报 `flagged source frame`；
   APIC 的 `flags[1] != 0` 报 `not plain APIC`。
6. **展示层丢信息，字节层不丢**: `Frame::text()` 对 TXXX / COMM / USLT 只返回第一个
   终止符之后的 value，描述（TXXX 的 desc、COMM 的 desc）在 `--inspect` 里看不到，
   但 serialize 原样保留；非 T* / COMM / USLT 的帧在 `info()` 里只登记为 opaque。
   别把 `--inspect` 当作标签全集。
7. **FLAC 侧的两个特判不对称**: 只有键名恰好是 `tracknumber` / `discnumber` 时才会把
   `tracktotal`/`disctotal`/`totaltracks`/`totaldiscs` 拼成 `3/12`；写成 `TRACK=3` 时
   既不会拼 total，`TRACKTOTAL` 又因落在排除名单里被丢弃 —— 同一含义两种写法两种结果。
   FLAC 同名多值统一用 `" / "` 连接后再写一帧。
8. **封面的 mime 来源也不对称**: `--cover` 走 `Picture::from_bytes`，mime 由**魔数**嗅探；
   FLAC 路径走 `flac_picture`，mime 是块里**声明**的字符串且不做嗅探，之后
   `to_frame` 才用 `check_picture` 校验。于是声明 `image/webp`、或声明与内容不符的
   FLAC 封面会让整个 `--metadata-from` 失败，而不是降级或跳过。
9. **编码与元数据是两段式**: 先把音频编码落盘，之后才读 `--metadata-from` / `--cover`
   （src/main.rs:288）。标签源出错时输出文件已存在且没有标签，进程仍以非 0 退出；
   脚本不要把"输出文件存在"当成功判据。

## 12. ATRAC1 / ATRAC3 / ATRAC3plus 的元数据能力矩阵

三个族的标签面完全不同，不能拿一张图套三家。

| 族 | 容器 | 本仓库识别条件（`Oma::parse`，src/metadata.rs:703） | 元数据能力 |
| --- | --- | --- | --- |
| ATRAC3 LP2 132 k | EA3/OMA | 音频头 `EA3\x01\x00\x60\xff\xff` + format param `00 00 20 30`（4 字节全等） | 读 / 写 / 清 / 封面 / 导出，全支持 |
| ATRAC3 LP4 66 k | EA3/OMA | 同上 + format param `00 02 20 18`（4 字节全等） | 同上 |
| ATRAC3plus 10 档 | EA3/OMA | param 首字节 `01` 且 `profile >> 10 == 10` 且帧长落在 `PLUS_FRAME_BYTES` | 同上，但整条 3plus 管线硬绑立体声 44.1 kHz（src/atrac3plus/stream.rs:299） |
| ATRAC1 / SP | AEA / 裸码流 | `--sp` 人工提示，仅解码路径 | **无标签面**: 没有 EA3 头就没有标签块 |

- format param 位于 96 字节音频头的 offset 32..36，首字节是 codec family id。
  ffmpeg 的 omadec 同样以 `buf[32]` 分流 ATRAC3 / ATRAC3+ / MP3 / LPCM，其自述支持面
  不含 ATRAC1，与本项目"ATRAC1 不进 EA3 元数据路径"的取舍一致。
- LP2 / LP4 用**整 4 字节全等**匹配，比"族 id + 帧长字段"的通用解法严格: 任何其它
  ATRAC3 param 取值都直接得到 `unsupported codec profile: <hex>`，即使码流本身可解。
  这也是"标签编辑工具打不开某个 .oma"最常见的真实原因，跟标签本身无关。
- SP 的元数据只能靠外层容器（RIFF/WAV）携带，而本项目编码输入要求 44.1 kHz 立体声
  16 bit PCM WAV 且丢弃 WAV 内标签；`EA3 容器不承载 SP 码流`（src/decode.rs:380）。
- 解码方向同样不映射: `--decode` 输出的是 44 字节 canonical 头 + PCM
  （`wav_header`，src/decode.rs:656），不会把 ea3 标签转成 `id3 ` chunk 或 `LIST/INFO`。
  映射目前是单向的 —— 导入有路，导出无路。
