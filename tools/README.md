# `tools/` — 常量表与 golden 的出处校验

本目录是「**Rust 侧的每一个常量都能在冻结 Python 参考里找到依据**」这条要求的机械证明。
crate 运行时**不读取**任何 `.bin` / `.asm` / `.py`；所有常数都以 `pub static` 数组形式
内嵌，并由本目录里**纳入版本控制**的脚本从冻结参考推导出来。重跑脚本必须逐字节复现
`src/` 里已发布的文件，否则视为出处漂移（provenance drift）。

## 一键校验

```powershell
cd atrac3
python tools\verify_provenance.py            # 4 张常量表 + 生成器逐字节比对（秒级）
python tools\verify_provenance.py --scope    # 追加 encoder 侧 .bin 引用范围审计
python tools\verify_provenance.py --goldens  # 追加 golden 重算（部分很慢）
python tools\verify_provenance.py --goldens --only "short_fft|frame"
```

退出码非 0 表示有产物没能逐字节复现。环境变量：
`ATRAC_ROOT` 指向放有三套冻结参考的目录（默认为 crate 的上级目录）；
`WSL_DISTRO` 指定跑 x87 参考运行时用的 WSL 发行版（默认 `Ubuntu-24.04`）。

## 常量表生成器

| 已发布文件 | 生成器 | 运行方式 |
| --- | --- | --- |
| `src/tables.rs` | `gen_lp_tables.py` | Windows python |
| `src/tables2.rs` | `gen_tables2.py` | WSL python3（LP2/LP4 参考依赖 x87 运行时） |
| `src/atrac3plus/tables.rs` | `gen_plus_decoder_tables.py` | Windows python |
| `src/atrac3plus/encoder/tables.rs` | `gen_plus_encoder_tables.py` | Windows python，读 `plus_data_scope.json` |

生成器追求**可读**而非 canonical 排版，比对之前必须先格式化，这一步 `verify_provenance.py`
已经自动完成：

```powershell
python tools\gen_lp_tables.py work\_chk.rs
rustfmt --edition 2021 work\_chk.rs
Compare-Object (Get-Content src\tables.rs) (Get-Content work\_chk.rs) -SyncWindow 300
```

`plus_data_scope.py` 枚举 encoder 闭包引用到的所有 `.bin`，产出
`plus_data_scope.json`（encoder 生成器的输入，随仓库发布）；
`gen_plus_encoder_tables.py` 每次会写一份 `plus_encoder_tables_audit.json` 审计副本，
该文件是衍生物，不入库（校验时被重定向到临时目录）。

## 为什么还读了一次 `.bin`

`gen_lp_tables.py` 在**生成期**会 import 冻结的 LP2 engine，而该 engine 在 `import`
时就加载 `qmf_simd48.bin` / `qmf_simd96.bin` / `mdct_constants.bin`。这些值在参考里
没有闭式定义，属于二进制镜像里的设计常量，唯一诚实的做法就是照抄其数值并以
`pub static [u32; N]` 数组发布——这正是「最少用数组/矩阵数据结构」的要求。
有闭式的表（33 个频带边界、16 档增益阶码、LP4 联合权重）在 Rust 里由 `const fn`
在编译期计算，没有抄写。

## golden 生成器

> `golden/` 只保留在内部仓库：这些生成器要读私有参考转写记录与私有输入语料。
> 下表说明 golden 是怎么产生的，公开仓库不含该子目录。

| 子目录 | 内容 | 是否在自动循环里 |
| --- | --- | --- |
| `golden/plus/` | 14 个 `gen_plus_*_golden.py`，直接驱动冻结 R179 candidate 模块 | 是 |
| `golden/metadata/` | 2 个元数据/封面 golden 生成器 | 是 |
| `golden/probe/` | 10 个采集探针，`import work/plus_harvest` 脚手架 | 否（见下） |

`plus/`、`metadata/` 只依赖冻结参考 + `ATRAC_ROOT`，`--goldens` 会重跑它们并比对
`tests/data` 的 SHA-256；若产物发生变化说明 golden 已与参考不符，用
`git restore tests/data` 还原后再排查。

`probe/` 记录的是某些 golden 最初是怎么从参考里「采集」出来的，需要未入库的
`work/plus_harvest.py` 采集脚手架才能跑，因此只作为出处线索保留，不参与自动校验。
另有一批一次性试验脚本（`work/gen_golden*.py`、`work/plus_golden/*`）**没有**纳入版本
控制：它们写死了过期路径，产物已经以 checked-in golden 的形式固化，留着只会误导。

## 修改流程

1. 改生成器（**不要**直接改 `src/**/tables.rs`）；
2. `python tools\verify_provenance.py` 会失败，并把再生副本写到
   `target\provenance-*.rs`，与现有文件 diff 确认差异是预期的；
3. 用生成器覆盖 `src/` 里的目标文件 + `rustfmt --edition 2021`；
4. `cargo test`（golden 断言会立刻暴露数值变化），必要时同步重跑
   `python tools\verify_provenance.py --goldens`。
