//! atrac3 — pure-Rust ATRAC3 LP2 / LP4 encoder (bit-exact reference port).
//!
//! One binary, one shared core: bit/syntax/tables/DSP/gain/mode/WAV/writer/
//! progress are common to LP2 and LP4; only the rate profile differs.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use atrac3::decode;
use atrac3::lp2;
use atrac3::lp4;
use atrac3::progress::{format_hms, Progress, ProgressMode};
use atrac3::worker;

mod cli_plus;

/// 命令行任务: 编码 / 解码 / 查看 / 就地编辑 / 剥离 / 提取封面 / 比对。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Encode,
    Decode,
    Inspect,
    Edit,
    Strip,
    ExtractCover,
    Compare,
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Profile {
    Lp2,
    Lp4,
    Plus(u32),
}

impl Profile {
    fn label(self) -> &'static str {
        match self {
            Profile::Lp2 => "LP2",
            Profile::Lp4 => "LP4",
            Profile::Plus(_) => "ATRAC3plus",
        }
    }

    fn bitrate(self) -> String {
        match self {
            Profile::Lp2 => "132 kbps".to_string(),
            Profile::Lp4 => "66 kbps".to_string(),
            Profile::Plus(rate) => format!("{rate} kbps"),
        }
    }
}

struct Options {
    profile: Profile,
    input: PathBuf,
    output: PathBuf,
    max_blocks: Option<usize>,
    quiet: bool,
    progress: ProgressMode,
    stdin: bool,
    mode: Mode,
    overwrite: bool,
    raw_pcm: bool,
    meta: cli_plus::MetaRequest,
    /// Second input, used by --compare only.
    second: Option<PathBuf>,
    /// Which embedded picture --extract-cover should export.
    pic_index: usize,
    /// Explicit 20-byte ATRAC3plus content identifier.
    content_id: Option<Vec<u8>>,
    /// Diagnostic all-zero content identifier.
    minimal_header: bool,
    /// Decode front-end request: container and codec hints.
    decode: decode::Request,
    /// Decode writes the decoded stream to stdout instead of a file.
    to_stdout: bool,
}

const HELP: &str = "\natrac3  ——  纯 Rust 实现的 ATRAC3 (LP2 / LP4) 与 ATRAC3plus 编码器,
                  以及 ATRAC1 / ATRAC3 / ATRAC3plus 解码器

用法:
    atrac3 [选项] <输入.wav> [输出.oma]
    atrac3 [选项] --stdin -o <输出.oma>  < 输入.wav
    atrac3 --decode <输入> [输出.wav]
    atrac3 --decode <输入> -                   PCM WAV 直接写标准输出
    atrac3 --decode - - < 输入.oma             stdin -> stdout 纯管道
    atrac3 --decode <输入> --stdout | mpv -    解码直接播放
    atrac3 --inspect <输入.oma>
    atrac3 --edit <输入.oma> [-o <副本.oma>] --tag title=x --cover cover.jpg
    atrac3 --strip <输入.oma> -o <裸音频.oma>
    atrac3 --extract-cover <输入.oma> -o <封面图> [--index N]
    atrac3 --compare <A.oma> <B.oma>
    atrac3 --plus 256 --content-id <40位十六进制> <输入.wav> [输出.oma]

选项:
    --lp2               ATRAC3 LP2, 132 kbps (默认)
    --lp4               ATRAC3 LP4, 66 kbps
    --plus <kbps>       ATRAC3plus 码率 (32/48/64/96/128/160/192/256/320/352)
                        解码无需指定 (自动识别); 编码时选择输出码率
                        编码与解码均已与冻结参考实现逐字节比对验证
    --content-id <hex>  3plus 编码二选一: 40 位十六进制内容标识 (20 字节)
    --minimal-header    3plus 编码二选一: 全零内容标识, 仅供诊断
    --decode, -d        解码模式: ATRAC3plus / LP2 / LP4 / SP -> PCM WAV
                        容器与码率自动识别 (oma / riff / aea / 裸流)
    --format <模式>     与 --decode 合用: 强制容器格式
                        auto (默认) / oma / riff / aea / raw
    --sp                与 --decode 合用: 按 ATRAC1 / SP 解码裸码流
    --sp-tail-zero      与 --sp 合用: 追加全零尾帧, 补齐末帧延迟
    --input-channels <N>  与 --sp 合用: 码流声道数 1 / 2 (默认 2)
    --output-channels <N> 与 --sp 合用: 输出声道数 1 / 2 (默认 2)
    --stdout            与 --decode 合用: PCM 写到标准输出 (输出路径或位置参数写 - 等效)
                        WAV 头先行, 边解边 flush, 可直接管道给播放器
                        输入与输出可同时写 -, 即 atrac3 --decode - -
    --raw-pcm           与 --decode 合用: 输出裸 PCM 而不是 WAV
    --inspect           只查看 OMA 的容器与元数据, 不写任何文件
    --edit              就地修改已有 .oma 的标签 / 封面, 不重编码 (音频载荷逐字节不变)
                        默认就地原子替换; 给 -o 或第二个位置参数则写出副本
                        --in-place 显式声明就地修改 (与 -o 互斥)
    --strip             剥掉整个标签块, 只输出裸 EA3 音频流 (含 96 字节音频头)
    --extract-cover     导出内嵌封面为独立图片, --index 选择第几张 (默认 0)
    --compare A B       只比对两个 .oma 的音频载荷; 一致退出 0, 不一致退出 2
    --no-clobber        输出文件已存在时不要覆盖
    -o, --output <路径> 指定输出文件 (编码 .oma; 解码 .wav / .pcm)
                        默认按输入同名推导扩展名; 解码时 - 表示标准输出
    --stdin             从标准输入读取数据 (输入路径写 - 时效果相同)
                        管道模式下必须指定输出文件; 解码可用 --stdout、-o - 或位置参数 -
                        因此 atrac3 --decode - - 是完整的 stdin -> stdout 管道
    --index <N>         与 --extract-cover 合用: 导出第 N 张封面 (从 0 计数)
    --max-blocks <N>    只编码前 N 个 1024 采样源块 (调试用)
    -q, --quiet         静默: 不显示横幅 / 进度 / 摘要 (等价 --progress off)
    --progress <模式>   bar = 控制台进度条 (默认, 仅当 stdout 是终端)
                        percent = 逐行 Progress: NN% (整数, 供外部程序解析)
                        off = 关闭进度; 管道 / foobar2000 调用时自动使用 percent
    -h, --help          显示本帮助
    -V, --version       显示版本

元数据 (默认全部关闭, 不写标签也不写封面):
    --no-metadata       强制忽略下列所有元数据选项
    -t, --tag K=V       设置文本字段 (title/artist/album/track/... 或原始帧 ID)
    --remove-tag K      删除文本字段 (等价写法 --delete-tag K)
    --cover <路径>      写入封面图片 (JPEG / PNG)
                        封面写不进目标容器时只警告不失败: 图片能不能落进容器和音频
                        编码本身是两件事; atrac1 / .aea 容器没有封面区, 从不写封面
    --remove-cover      删除全部封面图片
    --metadata-from <F> 从 FLAC / OMA / ID3v2.3 / WAV 文件导入标签
    --clear-metadata    先清空原有标签再应用以上操作
    --keep-tags         编码: 把输入 WAV 的 id3 / LIST/INFO 标签带进 .oma
                        解码: 把 .oma 标签写进输出 WAV 的 id3 旁挂块
                        (两者默认都关闭 —— 参考实现的输出就是无标签的)
    --tag-policy <P>    auto (默认) / reference / lenient
                        reference = 只导入参考映射表里的字段 (字节级复现)
                        lenient   = 文本与 URL 帧族原样保留, 其余逐条报告
                        auto      = FLAC / OMA / ID3 源用 reference, 其余用 lenient
    --strict-tags       标签 / 封面写入失败时返回非零退出码 (编码与 --edit 均可用)
                        (默认只警告: 音频本身已经完整落盘)

输入要求: 立体声 / 44100 Hz / PCM 16 bit WAV。
编码过程以 4096 字节源块流式处理, 内存占用恒定, 输出原子替换。
默认输出仅包含 OMA 头与音频帧, 不写入标签、封面图片或 ReplayGain 信息。
进度条 (bar) 写到标准错误; percent 模式的 Progress: NN% 默认写到标准输出,
每 1% 一行, 单调递增且以 100% 收尾, 便于外部程序解析。
解码到 --stdout 时 Progress: NN% 自动改道标准错误, 以免污染 WAV 数据流;
WAV 头先写出并立即 flush, 播放器可边收边播。
本程序不内置声卡输出 (零第三方依赖); 需要直接播放请用管道交给播放器:
    atrac3 --decode 输入.oma --stdout | mpv -
    atrac3 --decode 输入.oma -        | mpv -
    atrac3 --decode - - < 输入.oma    | mpv -
    atrac3 --decode 输入.aea  --stdout | ffplay -nodisp -autoexit -
";

fn main() -> ExitCode {
    match worker::with_stack(run) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("\natrac3: 错误 — {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<u8, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut options = match parse_args(&argv) {
        Ok(Some(options)) => options,
        Ok(None) => {
            print!("{HELP}");
            return Ok(0);
        }
        Err(message) => {
            eprintln!("{message}\n使用 `atrac3 --help` 查看用法。");
            return Ok(1);
        }
    };

    let display_input = if options.stdin {
        "< 标准输入 (pipe)>".to_string()
    } else {
        options.input.display().to_string()
    };
    let display_output = if options.to_stdout {
        "< 标准输出 (pipe)>".to_string()
    } else {
        options.output.display().to_string()
    };
    if !options.quiet {
        let task = match options.mode {
            Mode::Encode => "编码",
            Mode::Decode => "解码",
            Mode::Inspect => "查看",
            Mode::Edit => "就地编辑",
            Mode::Strip => "剥离元数据",
            Mode::ExtractCover => "提取封面",
            Mode::Compare => "比对载荷",
        };
        let (profile_label, rate_label) = if options.mode == Mode::Decode {
            (
                "ATRAC3plus / LP2 / LP4 / SP".to_string(),
                "容器自动识别".to_string(),
            )
        } else if matches!(
            options.mode,
            Mode::Strip | Mode::ExtractCover | Mode::Compare
        ) {
            ("OMA".to_string(), "编解码器自动识别".to_string())
        } else {
            (
                options.profile.label().to_string(),
                options.profile.bitrate(),
            )
        };
        // stdout belongs to the decoded audio when piping, so the banner goes to stderr.
        let mut banner = console(options.to_stdout);
        let shown = writeln!(
            banner,
            "atrac3 v{VERSION} · 模式 {profile_label} ({rate_label}) · {task}"
        )
        .and_then(|()| writeln!(banner, "输入: {display_input}"))
        .and_then(|()| {
            if matches!(options.mode, Mode::Inspect | Mode::Compare) {
                Ok(())
            } else {
                writeln!(banner, "输出: {display_output}")
            }
        });
        if let Err(error) = shown {
            return Err(format!("写入横幅失败: {error}"));
        }
    }

    // --stdin 先把整段数据落到临时文件, 之后走与文件模式完全相同的管线。
    let spool = if options.stdin {
        let label = if options.mode == Mode::Decode {
            "解码".to_string()
        } else {
            options.profile.label().to_string()
        };
        let shown = decode::sink_mode(progress_mode(&options), options.to_stdout);
        let spooled = spool_stdin(&label, shown, options.to_stdout)?;
        options.input = spooled.path().to_path_buf();
        Some(spooled)
    } else {
        None
    };
    let result = dispatch(&options);
    drop(spool);
    result
}

/// 按模式分派。3plus / 元数据分支都不触碰 LP2 / LP4 编码管线。
fn dispatch(options: &Options) -> Result<u8, String> {
    match options.mode {
        Mode::Inspect => {
            let raw = read_file(&options.input)?;
            print!("{}", cli_plus::inspect(&raw)?);
            Ok(0)
        }
        Mode::Decode => {
            run_decode(options)?;
            Ok(0)
        }
        Mode::Strip => {
            run_strip(options)?;
            Ok(0)
        }
        Mode::ExtractCover => {
            run_extract_cover(options)?;
            Ok(0)
        }
        Mode::Compare => run_compare(options),
        Mode::Edit => {
            let in_place = same_file(&options.input, &options.output);
            let report = cli_plus::apply_between(
                &options.input,
                &options.output,
                &options.meta,
                in_place || options.overwrite,
            )?;
            if !options.quiet {
                print!("{report}");
            }
            Ok(0)
        }
        Mode::Encode => {
            match options.profile {
                Profile::Lp2 => run_lp2(options)?,
                Profile::Lp4 => run_lp4(options)?,
                Profile::Plus(rate) => run_plus(options, rate)?,
            }
            let mut request = options.meta.clone();
            cli_plus::resolve_keep_tags(&mut request, &options.input);
            if !options.quiet {
                if let Some(hint) = cli_plus::keep_tags_hint(&options.input, &options.meta) {
                    eprintln!("{hint}");
                }
            }
            if request.pending() {
                if !options.quiet {
                    println!("正在写入元数据 …");
                }
                // 音频已经完整落盘, 标签只是附加工件: 默认警告后仍算成功,
                // 只有 --strict-tags 或真正的写盘失败才让命令返回非零。
                match cli_plus::apply_to_file(&options.output, &request, true) {
                    Ok(report) => {
                        if !options.quiet {
                            print!("{report}");
                        }
                    }
                    Err(error) if request.strict_tags || error.starts_with("写入 ") => {
                        return Err(error);
                    }
                    Err(error) => {
                        eprintln!("atrac3: 警告 — 音频已写完, 但标签没有写进去: {error}");
                        eprintln!(
                            "atrac3: 提示 — 可单独补写: atrac3 --edit {} --metadata-from {}; \
                             加 --strict-tags 可让这种情况返回非零退出码。",
                            options.output.display(),
                            options.input.display()
                        );
                    }
                }
            }
            Ok(0)
        }
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("读取 {} 失败: {error}", path.display()))
}

fn run_decode(options: &Options) -> Result<(), String> {
    let raw = read_file(&options.input)?;
    let plan = decode::plan(&raw, &options.decode)?;
    // stdout carries the audio: the percentage protocol has to move to stderr.
    let mode = decode::sink_mode(progress_mode(options), options.to_stdout);
    let mut tag_note = None;
    let header = if options.raw_pcm {
        if options.decode.keep_tags {
            tag_note = Some("提示 --raw-pcm 不写 WAV 头, 标签未写入".to_string());
        }
        Vec::new()
    } else if options.decode.keep_tags {
        let (header, note) = decode::wav_header_with_tags(&raw, &plan)?;
        tag_note = note;
        header
    } else {
        decode::wav_header(plan.pcm_bytes(), plan.channels)?
    };
    if let Some(note) = tag_note {
        note_line(&note, options.to_stdout, options.quiet);
    }
    if options.to_stdout {
        // Header first, then flush as we go: a player can start immediately.
        let stdout = std::io::stdout();
        let mut sink = std::io::BufWriter::new(stdout.lock());
        sink.write_all(&header)
            .map_err(|error| format!("写入标准输出失败: {error}"))?;
        sink.flush()
            .map_err(|error| format!("写入标准输出失败: {error}"))?;
        let mut tee = decode::HashWriter::new(&mut sink);
        let summary = decode::run(&raw, &plan, &mut tee, mode)?;
        let pcm_sha = tee.finish_hex();
        sink.flush()
            .map_err(|error| format!("写入标准输出失败: {error}"))?;
        drop(sink);
        if !options.quiet {
            report_decode(&summary, &pcm_sha, "< 标准输出 (pipe)>", true)?;
        }
        return Ok(());
    }
    let mut buffer = header;
    let mut tee = decode::HashWriter::new(&mut buffer);
    let summary = decode::run(&raw, &plan, &mut tee, mode)?;
    let pcm_sha = tee.finish_hex();
    write_out(&options.output, &buffer, options.overwrite)?;
    if options.quiet {
        return Ok(());
    }
    report_decode(
        &summary,
        &pcm_sha,
        &options.output.display().to_string(),
        false,
    )
}

/// 控制台文案的落点: 音频进管道时 stdout 只属于 PCM, 文案一律改道 stderr。
fn console(audio_piped: bool) -> Box<dyn std::io::Write> {
    if audio_piped {
        Box::new(std::io::stderr())
    } else {
        Box::new(std::io::stdout())
    }
}

/// 打印一行关于输出容器的说明; 音频进管道时同样改道 stderr。
fn note_line(text: &str, audio_piped: bool, quiet: bool) {
    if quiet {
        return;
    }
    let mut sink = console(audio_piped);
    let _ = writeln!(sink, "{text}");
}

/// 打印解码摘要。音频进管道时 stdout 已被 PCM 占用, 摘要与 SHA 一律走 stderr,
/// 播放器才能原样吃下音频流。
fn report_decode(
    summary: &decode::Summary,
    pcm_sha: &str,
    destination: &str,
    audio_piped: bool,
) -> Result<(), String> {
    let mut sink = console(audio_piped);
    summary
        .report(summary.pcm_bytes, &mut sink)
        .and_then(|()| writeln!(sink, "PCM SHA256   {pcm_sha}"))
        .and_then(|()| writeln!(sink, "输出 {destination}"))
        .map_err(|error| format!("写入摘要失败: {error}"))
}

/// Effective progress mode once `--quiet` is taken into account.
fn progress_mode(options: &Options) -> ProgressMode {
    if options.quiet {
        ProgressMode::Off
    } else {
        options.progress
    }
}

fn make_progress(options: &Options, total: usize, label: &str) -> Progress {
    Progress::with_mode(total, label, progress_mode(options))
}

fn run_lp2(options: &Options) -> Result<(), String> {
    let mut progress = make_progress(options, 0, "[LP2] 编码");
    let mut total_holder: usize = 0;
    let summary = lp2::encode_wav(
        &options.input,
        &options.output,
        options.max_blocks,
        &mut total_holder,
        &mut |done, total, frames| {
            progress.set_total(total);
            progress.set_extra(&format!("frames={frames}"));
            progress.update(done);
        },
    );
    let summary = match summary {
        Ok(summary) => summary,
        Err(error) => {
            progress.abort();
            return Err(error);
        }
    };
    progress.finish();
    let elapsed = std::time::Duration::from_secs_f64(summary.elapsed_seconds);
    let rate = if summary.elapsed_seconds > 0.0 {
        summary.source_blocks_used as f64 / summary.elapsed_seconds
    } else {
        0.0
    };
    let seconds_audio = summary.source_samples_per_channel as f64 / 44100.0;
    if options.quiet {
        return Ok(());
    }
    println!("--------------------------------------------------------");
    println!("完成 {}  状态 {}", options.profile.label(), summary.status);
    println!("Bitrate: {}", options.profile.bitrate());
    println!(
        "源采样 {} / 声道   音频时长 {}",
        summary.source_samples_per_channel,
        format_hms(std::time::Duration::from_secs_f64(seconds_audio))
    );
    println!(
        "源块 {}  使用 {}  Finalize 零块 {}",
        summary.source_blocks, summary.source_blocks_used, summary.finalize_zero_blocks
    );
    println!(
        "编码帧 {}   Sound Unit {}",
        summary.lp2_frames, summary.sound_units
    );
    println!(
        "输出 {} 字节   增益组 {}   音调组 {}   活跃频带合计 {}",
        summary.output_bytes,
        summary.gain_groups_total,
        summary.tone_groups_total,
        summary.active_bands_total
    );
    println!("输入 SHA256  {}", summary.input_sha256);
    println!("载荷 SHA256  {}", summary.payload_sha256);
    println!("输出 SHA256  {}", summary.output_sha256);
    println!(
        "耗时 {}   平均 {:.1} blk/s   100.0%",
        format_hms(elapsed),
        rate
    );
    Ok(())
}

/// SHA-256 hex digest, matching `hashlib.sha256(...).hexdigest()`.
fn sha_hex(data: &[u8]) -> String {
    let mut hasher = atrac3::sha256::Sha256::new();
    hasher.update(data);
    hasher.finish_hex()
}

/// Atomic output write with the CLI error wording.
fn write_out(path: &Path, data: &[u8], overwrite: bool) -> Result<(), String> {
    atrac3::metadata::atomic_write(path, data, overwrite)
        .map_err(|error| format!("写入 {} 失败: {error}", path.display()))
}

/// `strip`: drop the tag block entirely, keep the bare EA3 audio stream.
///
/// The stream still starts with the 96-byte `EA3\x01` audio header, so it is a
/// valid ATRAC/ATRAC3plus payload on its own; this is exactly what
/// `--clear-metadata` leaves behind when the resulting tag is empty.
fn run_strip(options: &Options) -> Result<(), String> {
    let raw = read_file(&options.input)?;
    let oma = atrac3::metadata::Oma::parse(&raw)?;
    let codec = oma.codec.clone();
    let frame_bytes = oma.frame_bytes;
    let frames = oma.frames();
    let audio = oma.audio;
    let digest = sha_hex(&audio);
    let bytes = audio.len();
    write_out(&options.output, &audio, options.overwrite)?;
    if options.quiet {
        return Ok(());
    }
    println!("--------------------------------------------------------");
    println!("编解码器 {codec}   帧字节 {frame_bytes}   帧数 {frames}");
    println!("裸音频 {bytes} 字节 (含 96 字节 EA3 音频头)");
    println!("音频 SHA256  {digest}");
    println!("输出 {}", options.output.display());
    Ok(())
}

/// `extract-cover`: export one embedded APIC payload to its own file.
fn run_extract_cover(options: &Options) -> Result<(), String> {
    let raw = read_file(&options.input)?;
    let oma = atrac3::metadata::Oma::parse(&raw)?;
    let pictures = oma.tag.pictures()?;
    let picture = pictures
        .get(options.pic_index)
        .ok_or_else(|| "picture index out of range".to_string())?;
    let mime = picture.mime.clone();
    let kind = picture.kind;
    let description = picture.description.clone();
    let data = picture.data.clone();
    if !options.quiet {
        println!(
            "封面 #{}   MIME {}   类型 {kind}   描述 {description}   {} 字节",
            options.pic_index,
            if mime.is_empty() {
                "(未声明)"
            } else {
                &mime
            },
            data.len(),
        );
    }
    write_out(&options.output, &data, options.overwrite)?;
    if !options.quiet {
        println!("输出 {}", options.output.display());
    }
    Ok(())
}

/// `compare`: audio payload comparison only.
///
/// Mirrors `atrac_tool.py`: exit status 0 when the payloads match byte for
/// byte, 2 otherwise; the container/tag may legitimately differ.
fn run_compare(options: &Options) -> Result<u8, String> {
    let second = options
        .second
        .as_ref()
        .ok_or_else(|| "--compare 需要两个 .oma 输入文件".to_string())?;
    let left = atrac3::metadata::Oma::parse(&read_file(&options.input)?)?;
    let right = atrac3::metadata::Oma::parse(&read_file(second)?)?;
    let left_tag = left.tag.serialize(atrac3::metadata::Padding::Native)?;
    let right_tag = right.tag.serialize(atrac3::metadata::Padding::Native)?;
    let left_head = &left.audio[..8];
    let right_head = &right.audio[..8];
    let left_tail = &left.audio[96..];
    let right_tail = &right.audio[96..];
    let ea3_exact = left_head == right_head;
    let payload_exact = left_tail == right_tail;
    let audio_exact = left.audio == right.audio;
    let metadata_exact = left_tag == right_tag;
    let first = sha_hex(left_tail);
    let second_digest = sha_hex(right_tail);
    if options.quiet {
        println!(
            "{{\"ea3_exact\": {}, \"payload_exact\": {}, \"audio_exact\": {}, \
\"metadata_exact\": {}, \"payload_sha256_first\": \"{first}\", \
\"payload_sha256_second\": \"{second_digest}\"}}",
            i64::from(ea3_exact),
            i64::from(payload_exact),
            i64::from(audio_exact),
            i64::from(metadata_exact),
        );
        return Ok(if payload_exact { 0 } else { 2 });
    }
    for (label, path, oma, tail, digest) in [
        ("A", &options.input, &left, left_tail, &first),
        ("B", second, &right, right_tail, &second_digest),
    ] {
        println!(
            "{label}  {}   {} / {} B 帧 / {} 帧   载荷 {} 字节",
            path.display(),
            oma.codec,
            oma.frame_bytes,
            oma.frames(),
            tail.len(),
        );
        println!("   载荷 SHA256  {digest}");
    }
    println!("--------------------------------------------------------");
    for (label, flag) in [
        ("EA3 音频头一致", ea3_exact),
        ("音频载荷逐字节一致", payload_exact),
        ("完整音频流一致", audio_exact),
        ("标签块序列化一致", metadata_exact),
    ] {
        println!("{:<16}{}", label, if flag { "是" } else { "否" });
    }
    println!("--------------------------------------------------------");
    if payload_exact {
        println!("结论 两个文件的音频载荷完全相同 (退出码 0)");
    } else {
        println!("结论 音频载荷不同 (退出码 2)");
    }
    Ok(if payload_exact { 0 } else { 2 })
}

/// `bytes.fromhex()` plus the reference 20-byte length check.
fn parse_content_id(raw: &str) -> Result<Vec<u8>, String> {
    let compact: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.len() % 2 != 0 {
        return Err("content-id 需要十六进制文本, 40 位 = 20 字节".to_string());
    }
    let codes = compact.as_bytes();
    let mut bytes = Vec::with_capacity(codes.len() / 2);
    let mut position = 0usize;
    while position < codes.len() {
        let pair = [codes[position], codes[position + 1]];
        let mut value = 0u8;
        for code in pair {
            let digit = (code as char)
                .to_digit(16)
                .ok_or_else(|| "content-id 含非十六进制字符".to_string())?;
            value = value * 16 + digit as u8;
        }
        bytes.push(value);
        position += 2;
    }
    if bytes.len() != 20 {
        return Err("content-id must be 20 bytes".to_string());
    }
    Ok(bytes)
}

/// Render an encoder-layer error, keeping the reference exception wording.
fn plus_error(error: atrac3::atrac3plus::encoder::error::EncoderError) -> String {
    match error {
        atrac3::atrac3plus::encoder::error::EncoderError::Unported(message) => {
            format!("ATRAC3plus 编码器命中参考实现的 NotImplementedError — {message}")
        }
        other => other.to_string(),
    }
}

/// `encode_oma` / `encode_oma_minimal` as a streaming CLI pass.
///
/// The reference `_encode_file` hands the whole PCM to a single
/// `Process(pcm, 2)`.  With `flag = 2` it only dispatches 0x40000-sized groups
/// while more than 0x40000 bytes stay buffered, then one final group with
/// `final = True`.  PCM is therefore staged in 0x40000-byte chunks handed over
/// with `flag = 0`, which buffers and dispatches on the same 0x40000 boundary
/// without the `flag = 1` per-call `count` dispatch — that one trips the
/// `blocks < STARTUP_COUNT` gate on the very first block and returns
/// `E_CODEC_INPUT` — plus a final `Process(…, 2)`.  The dispatch sequence, and
/// therefore the payload, matches the one-shot reference call while memory
/// stays flat and the progress bar stays live.
fn run_plus(options: &Options, rate: u32) -> Result<(), String> {
    use atrac3::atrac3plus::encoder::candidate::CandidateCore;
    use atrac3::atrac3plus::encoder::container::{self, CidInput, Ea3EncoderSession};
    use atrac3::atrac3plus::encoder::stream::PROCESS_BUFFER_BYTES;
    use atrac3::atrac3plus::stream::frame_bytes_for_rate;

    let mut reader = atrac3::wav::WavReader::open(&options.input)?;
    let info = reader.info().clone();
    let full_blocks = info.full_input_blocks();
    let blocks = options.max_blocks.unwrap_or(full_blocks).min(full_blocks);
    let pcm_total = (blocks * atrac3::wav::BLOCK_BYTES)
        .min(info.samples_per_channel() * atrac3::wav::BYTES_PER_FRAME);
    let cid = if options.minimal_header {
        CidInput::Absent
    } else {
        CidInput::Bytes(options.content_id.clone().unwrap_or_default())
    };
    let estimate =
        container::estimate_checked(pcm_total as i64, i64::from(rate)).map_err(plus_error)?;
    let frame_bytes = frame_bytes_for_rate(rate).unwrap_or(0);
    let mut progress = make_progress(options, pcm_total, "[3plus] 编码");
    progress.set_extra(&format!("预计输出 {}", format_bytes(estimate)));
    let core = match CandidateCore::new(rate) {
        Ok(core) => core,
        Err(error) => {
            progress.abort();
            return Err(plus_error(error));
        }
    };
    let mut session = match Ea3EncoderSession::new(pcm_total as i64, i64::from(rate), cid, core) {
        Ok(session) => session,
        Err(error) => {
            progress.abort();
            return Err(plus_error(error));
        }
    };
    if let Err(error) = session.enter() {
        progress.abort();
        return Err(plus_error(error));
    }
    let mut payload: Vec<u8> = Vec::with_capacity(estimate);
    let mut staging: Vec<u8> = Vec::with_capacity(PROCESS_BUFFER_BYTES);
    let outcome = (|| -> Result<(), String> {
        for index in 0..blocks {
            let block = reader.read_block(index)?;
            let offset = index * atrac3::wav::BLOCK_BYTES;
            let end = (offset + atrac3::wav::BLOCK_BYTES).min(pcm_total);
            staging.extend_from_slice(&block[..end - offset]);
            // Only a chunk with more PCM behind it may close as `final = False`;
            // a chunk that ends the file must leave through `flag = 2` so the
            // Reference drain tail is issued exactly once.
            if staging.len() == PROCESS_BUFFER_BYTES && end < pcm_total {
                let result = session.process(&staging, 0).map_err(plus_error)?;
                if result.status != 0 {
                    return Err(format!("encoder Process failed: {:#010x}", result.status));
                }
                payload.extend_from_slice(&result.payload);
                staging.clear();
            }
            progress.update(end);
        }
        let result = session.process(&staging, 2).map_err(plus_error)?;
        if result.status != 0 {
            return Err(format!("encoder Process failed: {:#010x}", result.status));
        }
        payload.extend_from_slice(&result.payload);
        Ok(())
    })();
    if let Err(message) = outcome {
        session.exit();
        progress.abort();
        return Err(message);
    }
    let header = match session.finalize_header() {
        Ok(header) => header,
        Err(error) => {
            session.exit();
            progress.abort();
            return Err(plus_error(error));
        }
    };
    if header.status != 0 {
        session.exit();
        progress.abort();
        return Err(format!(
            "encoder Header Finalize failed: {:#010x}",
            header.status
        ));
    }
    session.exit();
    progress.finish();
    let mut file = header.payload;
    file.extend_from_slice(&payload);
    write_out(&options.output, &file, options.overwrite)?;
    if options.quiet {
        return Ok(());
    }
    println!("--------------------------------------------------------");
    println!(
        "完成 ATRAC3plus {rate} kbps   帧字节 {frame_bytes}   帧数 {}",
        (file.len().saturating_sub(96)) / frame_bytes.max(1)
    );
    println!("Bitrate: {}", options.profile.bitrate());
    println!(
        "源采样 {} / 声道   音频时长 {}",
        info.samples_per_channel(),
        format_hms(std::time::Duration::from_secs_f64(
            info.samples_per_channel() as f64 / info.sample_rate as f64
        ))
    );
    println!("估算输出 {estimate} 字节   实际写出 {} 字节", file.len());
    println!("输出 SHA256  {}", sha_hex(&file));
    println!("输出 {}", options.output.display());
    Ok(())
}

fn parse_args(argv: &[String]) -> Result<Option<Options>, String> {
    let mut profile = Profile::Lp2;
    let mut explicit_profile = false;
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut max_blocks: Option<usize> = None;
    let mut quiet = false;
    let mut progress: Option<ProgressMode> = None;
    let mut from_stdin = false;
    let mut mode = Mode::Encode;
    let mut overwrite = true;
    let mut raw_pcm = false;
    let mut meta = cli_plus::MetaRequest::default();
    let mut meta_used = 0usize;
    let mut pic_index = 0usize;
    let mut index_used = false;
    let mut content_id: Option<Vec<u8>> = None;
    let mut minimal_header = false;
    let mut decode_format = decode::FormatHint::Auto;
    let mut keep_tags = false;
    let mut tag_policy = cli_plus::TagPolicyArg::Auto;
    let mut strict_tags = false;
    let mut sp_hint = false;
    let mut sp_tail_zero = false;
    let mut sp_in_channels: u16 = 2;
    let mut sp_out_channels: u16 = 2;
    let mut to_stdout = false;
    let mut in_place = false;
    let mut index = 0usize;
    while index < argv.len() {
        let argument = argv[index].as_str();
        index += 1;
        match argument {
            "--help" | "-h" => return Ok(None),
            "--version" | "-V" => {
                println!("atrac3 {VERSION}");
                return Ok(None);
            }
            "--lp2" => {
                profile = Profile::Lp2;
                explicit_profile = true;
            }
            "--lp4" => {
                profile = Profile::Lp4;
                explicit_profile = true;
            }
            "--quiet" | "-q" => quiet = true,
            "--progress" => {
                let raw = next_value(argv, &mut index, argument)?;
                let parsed = ProgressMode::parse(&raw)
                    .ok_or_else(|| format!("--progress 需要 bar / percent / off, 收到 '{raw}'"))?;
                progress = Some(parsed);
            }
            "--stdin" => from_stdin = true,
            "--decode" | "-d" => mode = Mode::Decode,
            "--inspect" => mode = Mode::Inspect,
            "--edit" => mode = Mode::Edit,
            "--strip" => mode = Mode::Strip,
            "--extract-cover" => mode = Mode::ExtractCover,
            "--compare" => mode = Mode::Compare,
            "--index" => {
                let raw = next_value(argv, &mut index, argument)?;
                pic_index = raw
                    .parse::<usize>()
                    .map_err(|_| format!("--index 需要一个非负整数, 收到 '{raw}'"))?;
                index_used = true;
            }
            "--content-id" => {
                let raw = next_value(argv, &mut index, argument)?;
                content_id = Some(parse_content_id(&raw)?);
            }
            "--minimal-header" => minimal_header = true,
            "--raw-pcm" => raw_pcm = true,
            "--stdout" => to_stdout = true,
            "--format" => {
                let raw = next_value(argv, &mut index, argument)?;
                decode_format = decode::FormatHint::parse(&raw).ok_or_else(|| {
                    format!("--format 需要 auto / oma / riff / aea / raw, 收到 '{raw}'")
                })?;
            }
            "--sp" => sp_hint = true,
            "--sp-tail-zero" => sp_tail_zero = true,
            "--input-channels" => {
                sp_in_channels = parse_channels(argv, &mut index, argument)?;
            }
            "--output-channels" => {
                sp_out_channels = parse_channels(argv, &mut index, argument)?;
            }
            "--no-clobber" => overwrite = false,
            "--plus" | "--atrac3plus" | "--3plus" => {
                let raw = next_value(argv, &mut index, argument)?;
                let digits = raw.trim().trim_end_matches("kbps").trim();
                let rate = digits
                    .parse::<u32>()
                    .map_err(|_| format!("--plus 需要一个码率整数, 收到 '{raw}'"))?;
                profile = Profile::Plus(cli_plus::check_rate(rate)?);
                explicit_profile = true;
            }
            "--no-metadata" => {
                meta.disabled = true;
                meta_used += 1;
            }
            "--tag" | "-t" => {
                let raw = next_value(argv, &mut index, argument)?;
                meta.push_tag(&raw)?;
                meta_used += 1;
            }
            "--in-place" => in_place = true,
            "--remove-tag" | "--delete-tag" => {
                let raw = next_value(argv, &mut index, argument)?;
                meta.push_removal(&raw)?;
                meta_used += 1;
            }
            "--cover" => {
                let raw = next_value(argv, &mut index, argument)?;
                meta.cover = Some(PathBuf::from(raw));
                meta_used += 1;
            }
            "--metadata-from" => {
                let raw = next_value(argv, &mut index, argument)?;
                meta.metadata_from = Some(PathBuf::from(raw));
                meta_used += 1;
            }
            "--keep-tags" => {
                keep_tags = true;
                meta_used += 1;
            }
            "--tag-policy" => {
                let raw = next_value(argv, &mut index, argument)?;
                tag_policy = cli_plus::TagPolicyArg::parse(&raw)?;
                meta_used += 1;
            }
            "--strict-tags" => {
                strict_tags = true;
                meta_used += 1;
            }
            "--remove-cover" => {
                meta.remove_cover = true;
                meta_used += 1;
            }
            "--clear-metadata" => {
                meta.clear = true;
                meta_used += 1;
            }
            "--max-blocks" | "-b" => {
                let raw = next_value(argv, &mut index, argument)?;
                max_blocks = Some(
                    raw.parse::<usize>()
                        .map_err(|_| format!("--max-blocks 需要一个正整数, 收到 '{raw}'"))?,
                );
            }
            "--output" | "-o" => {
                let raw = next_value(argv, &mut index, argument)?;
                output = Some(PathBuf::from(raw));
            }
            value => {
                if value.starts_with("--") {
                    return Err(format!("未知选项 '{value}'"));
                }
                positional.push(PathBuf::from(value));
            }
        }
    }
    if positional
        .first()
        .is_some_and(|path| path == Path::new("-"))
    {
        positional.remove(0);
        from_stdin = true;
    }
    let positional_output = if from_stdin {
        positional.first()
    } else {
        positional.get(1)
    };
    let dash_output = output.as_deref().is_some_and(|path| path == Path::new("-"))
        || positional_output.is_some_and(|path| path == Path::new("-"));
    if dash_output && mode != Mode::Decode {
        return Err("- 作为输出只用于 --decode".to_string());
    }
    if to_stdout && mode != Mode::Decode {
        return Err("--stdout 只能与 --decode 同时使用".to_string());
    }
    if decode_format != decode::FormatHint::Auto && mode != Mode::Decode {
        return Err("--format 只用于解码".to_string());
    }
    if sp_hint && mode != Mode::Decode {
        return Err("--sp 只用于解码".to_string());
    }
    if sp_hint && explicit_profile {
        return Err("--sp 与 --lp2 / --lp4 / --plus 不能同时使用".to_string());
    }
    if sp_tail_zero && !sp_hint {
        return Err("--sp-tail-zero 只能与 --sp 同时使用".to_string());
    }
    if !sp_hint && (sp_in_channels != 2 || sp_out_channels != 2) {
        return Err("--input-channels / --output-channels 只能与 --sp 同时使用".to_string());
    }
    to_stdout |= dash_output;
    if in_place && output.is_some() {
        return Err("--in-place 与 -o/--output 只能二选一".to_string());
    }
    if meta.disabled && meta_used > 1 {
        return Err("--no-metadata 不能与其它元数据选项同时使用".to_string());
    }
    if meta.disabled {
        meta = cli_plus::MetaRequest::default();
    }
    if raw_pcm && mode != Mode::Decode {
        return Err("--raw-pcm 只能与 --decode 同时使用".to_string());
    }
    if keep_tags && !matches!(mode, Mode::Encode | Mode::Decode) {
        return Err("--keep-tags 只用于编码或解码".to_string());
    }
    if strict_tags && !matches!(mode, Mode::Encode | Mode::Edit | Mode::Strip) {
        return Err("--strict-tags 只用于编码或元数据编辑".to_string());
    }
    if index_used && mode != Mode::ExtractCover {
        return Err("--index 只能与 --extract-cover 同时使用".to_string());
    }
    if matches!(
        mode,
        Mode::Inspect | Mode::Strip | Mode::ExtractCover | Mode::Compare
    ) && explicit_profile
        && matches!(profile, Profile::Lp2 | Profile::Lp4)
    {
        let profile_flag = if profile == Profile::Lp4 {
            "--lp4"
        } else {
            "--lp2"
        };
        let mode_flag = match mode {
            Mode::Decode => "--decode",
            Mode::Strip => "--strip",
            Mode::ExtractCover => "--extract-cover",
            Mode::Compare => "--compare",
            Mode::Edit => "--edit",
            _ => "--inspect",
        };
        return Err(format!(
            "{profile_flag} 只用于编码, 不能与 {mode_flag} 同时使用"
        ));
    }
    if mode == Mode::Encode && matches!(profile, Profile::Plus(_)) {
        match (&content_id, minimal_header) {
            (Some(_), true) => {
                return Err("--content-id 与 --minimal-header 只能二选一".to_string())
            }
            (None, false) => {
                return Err(
                    "ATRAC3plus 编码必须指定 --content-id <40位十六进制> 或 --minimal-header"
                        .to_string(),
                )
            }
            _ => {}
        }
    }
    if (content_id.is_some() || minimal_header) && !matches!(profile, Profile::Plus(_)) {
        return Err("--content-id / --minimal-header 只用于 --plus 编码".to_string());
    }
    let progress = progress.unwrap_or_else(|| ProgressMode::detect(quiet));
    let mut decode_request = decode::Request {
        format: decode_format,
        sp_in_channels,
        sp_out_channels,
        sp_tail_zero,
        ..decode::Request::default()
    };
    meta.keep_tags = keep_tags;
    meta.policy = tag_policy;
    meta.strict_tags = strict_tags;
    decode_request.keep_tags = keep_tags;
    if mode == Mode::Decode {
        decode_request.codec_hint = if sp_hint {
            Some(decode::Codec::Sp)
        } else if explicit_profile {
            match profile {
                Profile::Lp2 => Some(decode::Codec::Lp2),
                Profile::Lp4 => Some(decode::Codec::Lp4),
                Profile::Plus(_) => Some(decode::Codec::Plus),
            }
        } else {
            None
        };
        if let Profile::Plus(rate) = profile {
            decode_request.plus_rate = Some(rate);
        }
    }
    if from_stdin {
        if mode == Mode::Edit {
            return Err("--edit 需要直接读写文件, 不能与 --stdin 同时使用".to_string());
        }
        if mode == Mode::Compare {
            return Err("--compare 需要两个本地文件, 不能与 --stdin 同时使用".to_string());
        }
        if mode == Mode::ExtractCover {
            return Err("--extract-cover 需要本地 .oma 输入, 不能与 --stdin 同时使用".to_string());
        }
        if positional.len() > 1 {
            return Err("--stdin 模式只能指定一个输出文件".to_string());
        }
        let output = if to_stdout {
            PathBuf::new()
        } else {
            match (output, positional.first()) {
                (Some(path), _) => path,
                (None, Some(path)) => path.clone(),
                (None, None) => {
                    return Err(
                        "--stdin 模式必须指定输出文件 (-o <输出.oma>, 解码可用 -o -)".to_string(),
                    )
                }
            }
        };
        return Ok(Some(Options {
            profile,
            input: PathBuf::new(),
            output,
            max_blocks,
            quiet,
            progress,
            stdin: true,
            mode,
            overwrite,
            raw_pcm,
            meta,
            second: None,
            pic_index,
            content_id,
            minimal_header,
            decode: decode_request.clone(),
            to_stdout,
        }));
    }
    if positional.is_empty() {
        return Err(if mode == Mode::Encode {
            "缺少输入 WAV 文件 (也可用 --stdin 从标准输入读取)".to_string()
        } else {
            "缺少输入 .oma 文件".to_string()
        });
    }
    if positional.len() > 2 {
        return Err("只能指定一个输入和一个输出文件".to_string());
    }
    if mode == Mode::Edit && !meta.pending() {
        return Err("--edit 需要至少一个元数据操作: --tag / --remove-tag / --cover / --remove-cover / --metadata-from / --clear-metadata".to_string());
    }
    if mode == Mode::Inspect {
        if positional.len() > 1 || output.is_some() {
            return Err("--inspect 只需要一个输入文件".to_string());
        }
        let input = positional[0].clone();
        if !input.exists() {
            return Err(format!("找不到输入文件 {}", input.display()));
        }
        return Ok(Some(Options {
            profile,
            input: input.clone(),
            output: input,
            max_blocks,
            quiet,
            progress,
            stdin: false,
            mode,
            overwrite,
            raw_pcm,
            meta,
            second: None,
            pic_index,
            content_id: content_id.clone(),
            minimal_header,
            decode: decode_request.clone(),
            to_stdout,
        }));
    }
    if mode == Mode::Compare {
        if output.is_some() {
            return Err("--compare 不写输出文件, 请不要给 -o".to_string());
        }
        if positional.len() != 2 {
            return Err("--compare 需要两个 .oma 输入文件".to_string());
        }
        for path in &positional {
            if !path.exists() {
                return Err(format!("找不到输入文件 {}", path.display()));
            }
        }
        return Ok(Some(Options {
            profile,
            input: positional[0].clone(),
            output: positional[0].clone(),
            max_blocks,
            quiet,
            progress,
            stdin: false,
            mode,
            overwrite,
            raw_pcm,
            meta,
            second: Some(positional[1].clone()),
            pic_index,
            content_id,
            minimal_header,
            decode: decode_request.clone(),
            to_stdout,
        }));
    }
    let input = positional[0].clone();
    if !input.exists() {
        return Err(format!("找不到输入文件 {}", input.display()));
    }
    let output = if to_stdout {
        PathBuf::new()
    } else {
        match (output, positional.get(1)) {
            (Some(path), _) => path,
            (None, Some(path)) => path.clone(),
            (None, None) => default_output(&input, mode, raw_pcm)?,
        }
    };
    if !to_stdout && mode != Mode::Edit && same_file(&input, &output) {
        return Err("output would overwrite input".to_string());
    }
    Ok(Some(Options {
        profile,
        input,
        output,
        max_blocks,
        quiet,
        progress,
        stdin: false,
        mode,
        overwrite,
        raw_pcm,
        meta,
        second: None,
        pic_index,
        content_id,
        minimal_header,
        decode: decode_request,
        to_stdout,
    }))
}

fn next_value(argv: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    if *index >= argv.len() {
        return Err(format!("{option} 缺少参数值"));
    }
    let value = argv[*index].clone();
    *index += 1;
    Ok(value)
}

/// `--input-channels` / `--output-channels`: ATRAC1 SP supports mono and stereo only.
fn parse_channels(argv: &[String], index: &mut usize, option: &str) -> Result<u16, String> {
    let raw = next_value(argv, index, option)?;
    let channels = raw
        .parse::<u16>()
        .map_err(|_| format!("{option} 需要 1 或 2, 收到 '{raw}'"))?;
    if channels == 1 || channels == 2 {
        Ok(channels)
    } else {
        Err(format!("{option} 需要 1 或 2, 收到 '{raw}'"))
    }
}

fn default_output(input: &Path, mode: Mode, raw_pcm: bool) -> Result<PathBuf, String> {
    let parent = input.parent().unwrap_or(Path::new("."));
    let stem = input
        .file_stem()
        .map(|value| value.to_string_lossy().to_string())
        .ok_or_else(|| "无法从输入文件名推导输出名".to_string())?;
    let extension = match mode {
        Mode::Encode => "oma",
        Mode::Decode => {
            if raw_pcm {
                "pcm"
            } else {
                "wav"
            }
        }
        Mode::Inspect => return Err("--inspect 不产生输出文件".to_string()),
        Mode::Compare => return Err("--compare 不产生输出文件".to_string()),
        Mode::ExtractCover => {
            return Err("--extract-cover 必须指定输出图片文件 (-o <封面图>)".to_string())
        }
        Mode::Strip => "audio.oma",
        Mode::Edit => return Ok(input.to_path_buf()),
    };
    Ok(parent.join(format!("{stem}.{extension}")))
}

fn same_file(left: &Path, right: &Path) -> bool {
    let left = std::fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    left == right
}
fn run_lp4(options: &Options) -> Result<(), String> {
    let mut progress = make_progress(options, 0, "[LP4] 编码");
    let mut total_holder: usize = 0;
    let summary = lp4::encode_wav(
        &options.input,
        &options.output,
        options.max_blocks,
        &mut total_holder,
        &mut |done, total, frames| {
            progress.set_total(total);
            progress.set_extra(&format!("frames={frames}"));
            progress.update(done);
        },
    );
    let summary = match summary {
        Ok(summary) => summary,
        Err(error) => {
            progress.abort();
            return Err(error);
        }
    };
    progress.finish();
    let elapsed = std::time::Duration::from_secs_f64(summary.elapsed_seconds);
    let rate = if summary.elapsed_seconds > 0.0 {
        summary.source_blocks_used as f64 / summary.elapsed_seconds
    } else {
        0.0
    };
    let seconds_audio = summary.source_samples_per_channel as f64 / 44100.0;
    if options.quiet {
        return Ok(());
    }
    println!("--------------------------------------------------------");
    println!("完成 {}  状态 {}", options.profile.label(), summary.status);
    println!("Bitrate: {}", options.profile.bitrate());
    println!(
        "源采样 {} / 声道   音频时长 {}",
        summary.source_samples_per_channel,
        format_hms(std::time::Duration::from_secs_f64(seconds_audio))
    );
    println!(
        "源块 {}  使用 {}  Finalize 零块 {}",
        summary.source_blocks, summary.source_blocks_used, summary.finalize_zero_blocks
    );
    println!(
        "编码帧 {}   联合帧 {} 字节",
        summary.frames,
        atrac3::lp4::FRAME_BYTES
    );
    println!(
        "第二声道 正常 {}   直通 {}   低预算早退 {}",
        summary.second_native, summary.second_bypass, summary.second_early_exit
    );
    if !summary.low_budget_frames.is_empty() {
        let shown: Vec<String> = summary
            .low_budget_frames
            .iter()
            .take(12)
            .map(|index| index.to_string())
            .collect();
        let more = summary.low_budget_frames.len().saturating_sub(12);
        if more > 0 {
            println!("低预算帧编号 {} … (另有 {more} 个)", shown.join(", "));
        } else {
            println!("低预算帧编号 {}", shown.join(", "));
        }
    }
    println!(
        "输出 {} 字节   增益组 {}   音调组 {}",
        summary.output_bytes, summary.gain_groups_total, summary.tone_groups_total
    );
    println!(
        "比特合计 首声道 {}   次声道 {}",
        summary.first_bits_total, summary.second_bits_total
    );
    println!("输入 SHA256  {}", summary.input_sha256);
    println!("载荷 SHA256  {}", summary.payload_sha256);
    println!("输出 SHA256  {}", summary.output_sha256);
    println!(
        "耗时 {}   平均 {:.1} blk/s   100.0%",
        format_hms(elapsed),
        rate
    );
    Ok(())
}

/// Whole-stdin spool kept in a temporary file that deletes itself on drop.
struct StdinSpool {
    path: PathBuf,
    file: Option<std::fs::File>,
}

impl StdinSpool {
    fn create(path: PathBuf) -> Result<StdinSpool, String> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("无法创建临时文件 {}: {error}", path.display()))?;
        Ok(StdinSpool {
            path,
            file: Some(file),
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StdinSpool {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

const SPOOL_CHUNK: usize = 128 * 1024;
const SOURCE_BLOCK_BYTES: usize = 4096;

fn spool_stdin(label: &str, mode: ProgressMode, audio_piped: bool) -> Result<StdinSpool, String> {
    // An outer driver such as foobar2000 reads a single monotonically rising
    // percentage stream, so the spooling phase must not publish its own 0..=100
    // run: the encode phase that follows owns the percentages.  The interactive
    // bar keeps its own line because a newline separates the two phases there.
    let receive_mode = if mode.is_percent() {
        ProgressMode::Off
    } else {
        mode
    };
    let mut spool = StdinSpool::create(temp_spool_path())?;
    let mut buffer = vec![0u8; SPOOL_CHUNK];
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let head = read_fill(&mut reader, &mut buffer)
        .map_err(|error| format!("读取标准输入失败: {error}"))?;
    let estimate = estimate_data_bytes(&buffer[..head]);
    spool_write(&mut spool, &buffer[..head])?;
    let mut received = head;
    let mut progress = match estimate {
        Some(data_bytes) => Some(Progress::with_mode(
            (data_bytes + SOURCE_BLOCK_BYTES - 1) / SOURCE_BLOCK_BYTES,
            &format!("[{label}] 接收"),
            receive_mode,
        )),
        None => None,
    };
    loop {
        let read = read_fill(&mut reader, &mut buffer)
            .map_err(|error| format!("读取标准输入失败: {error}"))?;
        if read == 0 {
            break;
        }
        spool_write(&mut spool, &buffer[..read])?;
        received += read;
        if let Some(progress) = progress.as_mut() {
            let total = progress.total().max(1);
            let done = (received / SOURCE_BLOCK_BYTES).min(total - 1);
            progress.update(done);
        }
    }
    let shown = match progress.as_mut() {
        Some(progress) => {
            progress.finish();
            receive_mode != ProgressMode::Off
        }
        None => false,
    };
    if mode == ProgressMode::Bar && !shown {
        let mut out = console(audio_piped);
        let _ = writeln!(out, "从标准输入接收 {}", format_bytes(received));
    }
    if received == 0 {
        return Err("--stdin 模式没有收到任何数据 (标准输入为空)".to_string());
    }
    Ok(spool)
}

fn spool_write(spool: &mut StdinSpool, data: &[u8]) -> Result<(), String> {
    let file = spool
        .file
        .as_mut()
        .ok_or_else(|| "临时文件已经关闭".to_string())?;
    file.write_all(data)
        .map_err(|error| format!("写入临时文件失败: {error}"))
}

fn read_fill<R: std::io::Read>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Display-only hint: byte size of the first `data` chunk, if visible in `head`.
fn estimate_data_bytes(head: &[u8]) -> Option<usize> {
    if head.len() < 12 || &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return None;
    }
    let mut position = 12usize;
    while position + 8 <= head.len() {
        let size = u32::from_le_bytes([
            head[position + 4],
            head[position + 5],
            head[position + 6],
            head[position + 7],
        ]) as usize;
        if &head[position..position + 4] == b"data" {
            if size == 0 || size == u32::MAX as usize {
                return None;
            }
            return Some(size);
        }
        position += 8 + size + (size & 1);
    }
    None
}

fn temp_spool_path() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("atrac3-stdin-{}-{}.wav", std::process::id(), nanos))
}

fn format_bytes(value: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;
    if value >= MIB {
        format!("{:.2} MiB ({value} 字节)", value as f64 / MIB as f64)
    } else if value >= KIB {
        format!("{:.1} KiB ({value} 字节)", value as f64 / KIB as f64)
    } else {
        format!("{value} 字节")
    }
}
