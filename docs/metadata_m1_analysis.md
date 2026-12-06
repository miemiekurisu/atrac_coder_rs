# ATRAC3 / ATRAC3plus OMA 元数据写入接口分析

参考实现（三份完全一致，SHA256 AB260F75...226A88，15050 字节 / 272 行）:

- ATRAC3_LP2_R158_Metadata_M1/CURRENT_v1.0.6_R158/atrac_metadata.py
- ATRAC3_LP4_R31_Metadata_M1/**/atrac_metadata.py
- ATRAC3plus_R179_Metadata_M1/R179_final_audit/atrac_metadata.py
- 同目录 atrac_tool.py（8848 字节 / 127 行）是它的 CLI 外壳

Rust 实现全部集中在 src/metadata.rs（1018 行），CLI 外壳在 src/main.rs 与 src/cli_plus.rs。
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
| _decode_text / _split_encoded | decode_text / split_encoded | 编码字节 0/1/2 -> latin1/utf16/utf8 |
| class Frame | Frame + new / with_flags / serialize / text | flags 原样保留, 不参与计算 |
| text_frame(id, value) | text_frame | 统一写 encoding=2 (UTF-8) |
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

- 写入统一 encoding=2（UTF-8, 无 BOM, 无尾 NUL），这是与 native 观测一致的最小写法。
- 读取要按帧内 encoding 字节解码: 0 -> latin1, 1 -> UTF-16LE 带 BOM, 2 -> UTF-8。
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
- from_file 只按扩展名推 mime，实际 mime 仍由 check_picture 的判定结果决定。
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
