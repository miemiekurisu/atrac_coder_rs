//! Strict Rust transcription of the recovered reference +0x17E00 routine executor.
//!
//! This is a 1:1 port of the reference Python executor: it runs the *text form*
//! disassembly, transcribed into const tables by `tools/gen_lp_tables.py`,
//! with the same Python semantics.  No binary blob, DLL, or native codec is used.
//!
//! Faithfulness notes:
//!   * the FPU stack holds Python `float` (f64) values, not x87 80-bit;
//!   * stores go through the reference `struct.pack('<f', value)` rules;
//!   * `add`/`inc`/`dec` leave CF untouched, exactly like the reference;
//!   * memory is sparse and reads as zero where unwritten.

use crate::tables::{ASM_ARGS, ASM_OP, ASM_PC, X87_CONST_ADDR, X87_CONST_VALUE};

const MASK: u32 = 0xffff_ffff;
const PC_START: u32 = 0x017e_7e00;

// ---------------------------------------------------------------- instructions

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Mov,
    Lea,
    Push,
    Pop,
    Xor,
    Cmp,
    Test,
    Add,
    Sub,
    And,
    Shl,
    Shr,
    Inc,
    Dec,
    Neg,
    Fld,
    Fst,
    Fstp,
    Fcom,
    Fcomp,
    Fcompp,
    Fmul,
    Fdiv,
    Fnstsw,
    Jmp,
    Je,
    Jne,
    Jl,
    Jle,
    Jge,
    Jp,
    Jnp,
    Ret,
}

fn decode_op(name: &str) -> Op {
    match name {
        "mov" => Op::Mov,
        "lea" => Op::Lea,
        "push" => Op::Push,
        "pop" => Op::Pop,
        "xor" => Op::Xor,
        "cmp" => Op::Cmp,
        "test" => Op::Test,
        "add" => Op::Add,
        "sub" => Op::Sub,
        "and" => Op::And,
        "shl" => Op::Shl,
        "shr" => Op::Shr,
        "inc" => Op::Inc,
        "dec" => Op::Dec,
        "neg" => Op::Neg,
        "fld" => Op::Fld,
        "fst" => Op::Fst,
        "fstp" => Op::Fstp,
        "fcom" => Op::Fcom,
        "fcomp" => Op::Fcomp,
        "fcompp" => Op::Fcompp,
        "fmul" => Op::Fmul,
        "fdiv" => Op::Fdiv,
        "fnstsw" => Op::Fnstsw,
        "jmp" => Op::Jmp,
        "je" => Op::Je,
        "jne" => Op::Jne,
        "jl" => Op::Jl,
        "jle" => Op::Jle,
        "jge" => Op::Jge,
        "jp" => Op::Jp,
        "jnp" => Op::Jnp,
        "ret" => Op::Ret,
        other => panic!("unsupported instruction '{other}'"),
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Term {
    /// +1 or -1, mirroring the sign captured by the reference address regex.
    sign: i8,
    /// Register index, or -1 when the term is a bare constant.
    reg: i8,
    scale: i64,
    imm: i64,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Addr {
    terms: [Term; 4],
    count: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Operand {
    Reg(u8),
    Ah,
    Ax,
    Mem(Addr),
    St(u32),
    Imm(u32),
}

#[derive(Clone, Copy, Debug)]
pub struct Instr {
    op: Op,
    /// Destination / first operand (for `fld` and the float helpers this is the
    /// operand the reference actually reads).
    a: Operand,
    /// Second operand: source for integer ops, float source for fcom/fmul/....
    b: Operand,
    has_b: bool,
    /// Raw first operand text was exactly `ah`, selecting the 8-bit flag path.
    byte_op: bool,
    /// `fld st(0)` / `fstp st(0)` special cases of the reference executor.
    fld_dup: bool,
    fst_skip: bool,
    /// Fall-through index, `None` when the reference target is not an instruction.
    next: Option<u16>,
    jump: Option<u16>,
}

// ------------------------------------------------------------------- utilities

fn reg_index(name: &str) -> Option<u8> {
    Some(match name {
        "eax" => 0,
        "ecx" => 1,
        "edx" => 2,
        "ebx" => 3,
        "esp" => 4,
        "ebp" => 5,
        "esi" => 6,
        "edi" => 7,
        _ => return None,
    })
}

/// `int(text, 0)` restricted to the literal syntax the disassembly uses.
pub fn py_int(text: &str) -> i64 {
    let t = text.trim();
    let (negative, body) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = t.strip_prefix('+') {
        (false, r)
    } else {
        (false, t)
    };
    let (base, digits) = if let Some(r) = body.strip_prefix("0x") {
        (16, r)
    } else if let Some(r) = body.strip_prefix("0o") {
        (8, r)
    } else if let Some(r) = body.strip_prefix("0b") {
        (2, r)
    } else {
        (10, body)
    };
    if digits.is_empty() {
        panic!("invalid integer literal '{text}'");
    }
    let mut value: i64 = 0;
    for ch in digits.chars() {
        if ch == '_' {
            continue;
        }
        let digit = ch
            .to_digit(base)
            .unwrap_or_else(|| panic!("invalid integer literal '{text}'"));
        value = value
            .checked_mul(base as i64)
            .and_then(|v| v.checked_add(digit as i64))
            .unwrap_or_else(|| panic!("integer literal '{text}' out of range"));
    }
    if negative {
        -value
    } else {
        value
    }
}

fn split_terms(body: &str, raw: &str) -> Vec<(i8, String)> {
    // re.findall(r'([+-]?)\s*([^+-]+)', body)
    let chars: Vec<char> = body.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let mut sign: i8 = 1;
        if chars[i] == '-' {
            sign = -1;
            i += 1;
        } else if chars[i] == '+' {
            i += 1;
        }
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let start = i;
        while i < chars.len() && chars[i] != '+' && chars[i] != '-' {
            i += 1;
        }
        if i == start {
            break;
        }
        let term: String = chars[start..i].iter().collect();
        let term = term.trim().to_string();
        if term.is_empty() {
            panic!("empty address term in '{raw}'");
        }
        out.push((sign, term));
    }
    out
}

/// `Transcript.expr`: strip Intel prefixes/brackets and split into signed terms.
fn parse_addr(raw: &str) -> Addr {
    let lower = raw.trim().to_lowercase();
    let mut body = lower.as_str();
    if let Some(r) = body.strip_prefix("dword ptr ") {
        body = r.trim();
    }
    if let Some(r) = body.strip_prefix("ds:") {
        body = r.trim();
    }
    if body.starts_with('[') && body.ends_with(']') && body.len() >= 2 {
        body = &body[1..body.len() - 1];
    }
    let mut addr = Addr::default();
    for (sign, term) in split_terms(body, raw) {
        if addr.count as usize == addr.terms.len() {
            panic!("address '{raw}' has too many terms");
        }
        let parsed = if let Some(pos) = term.find('*') {
            let (name, scale) = (&term[..pos], &term[pos + 1..]);
            match reg_index(name.trim()) {
                Some(r) => Term {
                    sign,
                    reg: r as i8,
                    scale: py_int(scale),
                    imm: 0,
                },
                None => panic!("bad indexed term '{term}' in '{raw}'"),
            }
        } else if let Some(r) = reg_index(&term) {
            Term {
                sign,
                reg: r as i8,
                scale: 1,
                imm: 0,
            }
        } else {
            Term {
                sign,
                reg: -1,
                scale: 0,
                imm: py_int(&term),
            }
        };
        addr.terms[addr.count as usize] = parsed;
        addr.count += 1;
    }
    addr
}

/// `Transcript.get` operand classification.
fn decode_get(raw: &str) -> Operand {
    let s = raw.trim().to_lowercase();
    if let Some(r) = reg_index(&s) {
        return Operand::Reg(r);
    }
    match s.as_str() {
        "ah" => return Operand::Ah,
        "ax" => return Operand::Ax,
        _ => {}
    }
    if s.starts_with("dword ptr ") {
        return Operand::Mem(parse_addr(&s));
    }
    if s.starts_with("st(") {
        return Operand::St(st_index(&s, raw));
    }
    Operand::Imm(py_int(&s) as u32)
}

fn st_index(s: &str, raw: &str) -> u32 {
    let inner = s
        .get(3..s.len().saturating_sub(1))
        .unwrap_or_else(|| panic!("bad st operand '{raw}'"));
    py_int(inner.trim()) as u32
}

fn decode_addr_operand(raw: &str) -> Operand {
    Operand::Mem(parse_addr(raw))
}

// ------------------------------------------------------------------ sparse mem

const PAGE_SHIFT: usize = 8;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;

#[derive(Clone)]
struct Page {
    base: u32,
    data: [u8; PAGE_SIZE],
}

/// Sparse byte memory: unwritten bytes read as zero, matching the reference dict.
#[derive(Clone, Default)]
pub struct Mem {
    slots: Vec<Option<Box<Page>>>,
    mask: usize,
    len: usize,
}

fn page_hash(page: u32) -> usize {
    let mut x = page as usize;
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

impl Mem {
    fn new() -> Mem {
        Mem {
            slots: vec![None; 64],
            mask: 63,
            len: 0,
        }
    }

    fn find(&self, page: u32) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mut i = page_hash(page) & self.mask;
        for _ in 0..self.slots.len() {
            match &self.slots[i] {
                None => return None,
                Some(p) => {
                    if p.base == page {
                        return Some(i);
                    }
                }
            }
            i = (i + 1) & self.mask;
        }
        None
    }

    fn grow(&mut self) {
        let cap = (self.slots.len() + 1) * 2;
        let mut fresh: Vec<Option<Box<Page>>> = (0..cap).map(|_| None).collect();
        let mask = cap - 1;
        for slot in self.slots.drain(..) {
            if let Some(p) = slot {
                let mut i = page_hash(p.base) & mask;
                while fresh[i].is_some() {
                    i = (i + 1) & mask;
                }
                fresh[i] = Some(p);
            }
        }
        self.slots = fresh;
        self.mask = mask;
    }

    fn page_mut(&mut self, page: u32) -> usize {
        if let Some(i) = self.find(page) {
            return i;
        }
        if (self.len + 1) * 2 >= self.slots.len() {
            self.grow();
        }
        let mut i = page_hash(page) & self.mask;
        while self.slots[i].is_some() {
            i = (i + 1) & self.mask;
        }
        self.slots[i] = Some(Box::new(Page {
            base: page,
            data: [0; PAGE_SIZE],
        }));
        self.len += 1;
        i
    }

    pub fn byte(&self, addr: u32) -> u8 {
        match self.find(addr >> PAGE_SHIFT) {
            Some(i) => self.slots[i].as_ref().unwrap().data[(addr as usize) & (PAGE_SIZE - 1)],
            None => 0,
        }
    }

    pub fn set_byte(&mut self, addr: u32, v: u8) {
        let page = addr >> PAGE_SHIFT;
        let i = self.page_mut(page);
        let off = (addr as usize) & (PAGE_SIZE - 1);
        self.slots[i].as_mut().unwrap().data[off] = v;
    }

    pub fn r32(&self, addr: u32) -> u32 {
        let page = addr >> PAGE_SHIFT;
        let off = (addr as usize) & (PAGE_SIZE - 1);
        if off + 4 <= PAGE_SIZE {
            if let Some(i) = self.find(page) {
                let d = &self.slots[i].as_ref().unwrap().data[off..off + 4];
                return u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
            }
            return 0;
        }
        let mut out = 0u32;
        for i in 0..4 {
            out |= (self.byte(addr + i) as u32) << (8 * i);
        }
        out
    }

    pub fn w32(&mut self, addr: u32, v: u32) {
        let page = addr >> PAGE_SHIFT;
        let off = (addr as usize) & (PAGE_SIZE - 1);
        if off + 4 <= PAGE_SIZE {
            let i = self.page_mut(page);
            self.slots[i].as_mut().unwrap().data[off..off + 4].copy_from_slice(&v.to_le_bytes());
            return;
        }
        for i in 0..4 {
            self.set_byte(addr + i, (v >> (8 * i)) as u8);
        }
    }

    fn load(&mut self, base: u32, data: &[u8]) {
        for (i, byte) in data.iter().enumerate() {
            self.set_byte(base.wrapping_add(i as u32), *byte);
        }
    }

    pub fn dump(&self, base: u32, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| self.byte(base.wrapping_add(i as u32)))
            .collect()
    }
}

// -------------------------------------------------------------------- program

#[derive(Clone, Debug)]
pub struct Program {
    pub instrs: Vec<Instr>,
}

fn pc_index(pcs: &[u32], target: u32) -> Option<u16> {
    let pos = pcs.binary_search(&target).ok()?;
    if pos + 1 > u16::MAX as usize {
        panic!("program too large");
    }
    Some(pos as u16)
}

impl Program {
    /// Decode the embedded disassembly once, exactly as `parse_asm` would.
    pub fn load() -> Program {
        assert_eq!(ASM_PC.len(), ASM_OP.len());
        assert_eq!(ASM_PC.len(), ASM_ARGS.len());
        assert_eq!(ASM_PC.len(), 288);
        assert_eq!(ASM_PC[0], PC_START);
        for i in 1..ASM_PC.len() {
            assert!(ASM_PC[i - 1] < ASM_PC[i], "unsorted disassembly");
        }
        let last = ASM_PC.len() - 1;
        let sentinel = ASM_PC[last] + 1;
        let mut instrs = Vec::with_capacity(ASM_PC.len());
        for i in 0..ASM_PC.len() {
            let raw_op = ASM_OP[i].trim();
            let args = ASM_ARGS[i];
            let op = decode_op(raw_op);
            let next = if i + 1 < ASM_PC.len() {
                Some((i + 1) as u16)
            } else {
                None
            };
            // `nextpc not in instructions` in the reference: the sentinel falls off.
            let _ = sentinel;
            let mut ins = Instr {
                op,
                a: Operand::Imm(0),
                b: Operand::Imm(0),
                has_b: false,
                byte_op: false,
                fld_dup: false,
                fst_skip: false,
                next,
                jump: None,
            };
            let two = args.split_once(',');
            match op {
                Op::Mov
                | Op::Xor
                | Op::Cmp
                | Op::Test
                | Op::Add
                | Op::Sub
                | Op::And
                | Op::Shl
                | Op::Shr => {
                    let (dst, src) =
                        two.unwrap_or_else(|| panic!("'{raw_op}' needs two operands: '{args}'"));
                    ins.byte_op = dst == "ah";
                    ins.a = decode_get(dst);
                    ins.b = decode_get(src);
                    ins.has_b = true;
                }
                Op::Lea => {
                    let (dst, src) =
                        two.unwrap_or_else(|| panic!("lea needs two operands: '{args}'"));
                    ins.a = decode_get(dst);
                    ins.b = decode_addr_operand(src);
                    ins.has_b = true;
                }
                Op::Fmul | Op::Fdiv => {
                    let src = match two {
                        Some((_, second)) => second,
                        None => args,
                    };
                    ins.b = decode_get(src);
                    ins.has_b = true;
                }
                Op::Fcom | Op::Fcomp => {
                    if args.contains(',') {
                        panic!("unsupported float compare form '{args}'");
                    }
                    ins.b = decode_get(args);
                    ins.has_b = true;
                }
                Op::Fcompp => {
                    ins.b = Operand::St(1);
                    ins.has_b = true;
                }
                Op::Fld => {
                    ins.fld_dup = args.trim() == "st(0)";
                    if !ins.fld_dup {
                        ins.a = decode_get(args);
                    }
                }
                Op::Fst | Op::Fstp => {
                    ins.fst_skip = args.trim() == "st(0)";
                    if !ins.fst_skip {
                        ins.a = decode_get(args);
                    }
                }
                Op::Push | Op::Pop | Op::Inc | Op::Dec | Op::Neg | Op::Fnstsw => {
                    ins.a = decode_get(args);
                }
                Op::Jmp | Op::Je | Op::Jne | Op::Jl | Op::Jle | Op::Jge | Op::Jp | Op::Jnp => {
                    let target = py_int(args.trim()) as u32;
                    ins.jump = pc_index(&ASM_PC, target);
                }
                Op::Ret => {}
            }
            instrs.push(ins);
        }
        Program { instrs }
    }
}

// ----------------------------------------------------------------- transcript

const R_EAX: usize = 0;
const R_ECX: usize = 1;
const R_EDX: usize = 2;
const R_ESP: usize = 4;

/// Port of `x87_runtime_r34.Transcript`.
pub struct Transcript<'p> {
    pub mem: Mem,
    pub reg: [u32; 8],
    pub zf: bool,
    pub sf_flag: bool,
    pub of: bool,
    pub cf: bool,
    pub pf: bool,
    pub fpu: Vec<f64>,
    pub status: u32,
    pub pc: usize,
    pub steps: u64,
    pub max_fpu_depth: usize,
    prog: &'p Program,
}

fn f32_pack_bits(v: f64) -> u32 {
    // struct.pack('<f', v) plus the reference OverflowError fallback.  CPython
    // raises OverflowError exactly when the C double->float cast overflows to
    // infinity, and the fallback bits are the same infinity, so a plain
    // round-to-nearest cast reproduces both paths.
    if v.is_nan() {
        0x7fc0_0000
    } else {
        (v as f32).to_bits()
    }
}

impl<'p> Transcript<'p> {
    pub fn new(state: &[u8], spectrum: &[u8], mode: i32, prog: &'p Program) -> Transcript<'p> {
        assert_eq!(state.len(), 256);
        assert_eq!(spectrum.len(), 256);
        let mut mem = Mem::new();
        mem.load(0x5000_0000, state);
        mem.load(0x6000_0000, spectrum);
        for (addr, value) in X87_CONST_ADDR.iter().zip(X87_CONST_VALUE.iter()) {
            mem.w32(*addr, *value);
        }
        let mut reg = [0u32; 8];
        reg[R_ESP] = 0x7000_0800;
        reg[3] = 0xdead_babe;
        reg[6] = 0xbabe_face;
        reg[7] = 0x0102_0304;
        reg[5] = 0x7777_3333;
        reg[R_EAX] = 0x1234_5678;
        reg[R_ECX] = 0xaabb_ccdd;
        reg[2] = 0x9090_9090;
        mem.w32(0x7000_0800, 0x7654_3210);
        mem.w32(0x7000_0804, 0x5000_0000);
        mem.w32(0x7000_0808, 0x6000_0000);
        mem.w32(0x7000_080c, mode as u32 & MASK);
        Transcript {
            mem,
            reg,
            zf: false,
            sf_flag: false,
            of: false,
            cf: false,
            pf: false,
            fpu: Vec::new(),
            status: 0,
            pc: 0,
            steps: 0,
            max_fpu_depth: 0,
            prog,
        }
    }

    pub fn state(&self) -> Vec<u8> {
        self.mem.dump(0x5000_0000, 256)
    }

    pub fn spectrum(&self) -> Vec<u8> {
        self.mem.dump(0x6000_0000, 256)
    }

    fn eval_addr(&self, addr: Addr) -> u32 {
        let mut total: i64 = 0;
        for term in addr.terms.iter().take(addr.count as usize) {
            let value = if term.reg >= 0 {
                (self.reg[term.reg as usize] as i64).wrapping_mul(term.scale)
            } else {
                term.imm
            };
            total = if term.sign < 0 {
                total - value
            } else {
                total + value
            };
        }
        total as u32
    }

    fn get(&self, operand: Operand) -> u32 {
        match operand {
            Operand::Reg(r) => self.reg[r as usize],
            Operand::Ah => (self.reg[R_EAX] >> 8) & 0xff,
            Operand::Ax => self.reg[R_EAX] & 0xffff,
            Operand::Mem(a) => self.mem.r32(self.eval_addr(a)),
            Operand::Imm(v) => v,
            Operand::St(_) => panic!("cannot reinterpret an fpu register as a 32-bit integer"),
        }
    }

    fn put(&mut self, operand: Operand, v: u32) {
        let v = v & MASK;
        match operand {
            Operand::Reg(r) => self.reg[r as usize] = v,
            Operand::Ax => self.reg[R_EAX] = (self.reg[R_EAX] & 0xffff_0000) | (v & 0xffff),
            Operand::Ah => self.reg[R_EAX] = (self.reg[R_EAX] & 0xffff_00ff) | ((v & 0xff) << 8),
            Operand::Mem(a) => {
                let addr = self.eval_addr(a);
                self.mem.w32(addr, v);
            }
            _ => panic!("unsupported destination operand"),
        }
    }

    fn sf(&self, operand: Operand) -> f64 {
        f32::from_bits(self.get(operand)) as f64
    }

    fn store_f32(&mut self, operand: Operand, v: f64) {
        let bits = f32_pack_bits(v);
        self.put(operand, bits);
    }

    fn compare(&mut self, a: u32, b: u32, sub: bool, sz: u32) {
        let mask: u64 = (1u64 << sz) - 1;
        let sg: u64 = 1u64 << (sz - 1);
        let a = a as u64 & mask;
        let b = b as u64 & mask;
        let r = if sub {
            a.wrapping_sub(b) & mask
        } else {
            a & b & mask
        };
        self.zf = r == 0;
        self.sf_flag = (r & sg) != 0;
        self.pf = (r as u8).count_ones() % 2 == 0;
        if sub {
            self.cf = a < b;
            self.of = ((a ^ b) & (a ^ r) & sg) != 0;
        } else {
            self.cf = false;
            self.of = false;
        }
    }

    fn float_cmp(&mut self, a: f64, b: f64) {
        self.status = if a.is_nan() || b.is_nan() {
            0x4500
        } else if a < b {
            0x0100
        } else if a == b {
            0x4000
        } else {
            0
        };
    }

    fn taken(&self, op: Op) -> bool {
        match op {
            Op::Jmp => true,
            Op::Je => self.zf,
            Op::Jne => !self.zf,
            Op::Jl => self.sf_flag != self.of,
            Op::Jle => self.zf || (self.sf_flag != self.of),
            Op::Jge => self.sf_flag == self.of,
            Op::Jp => self.pf,
            Op::Jnp => !self.pf,
            other => panic!("unsupported condition {:?}", other),
        }
    }

    fn float_src(&self, ins: &Instr) -> f64 {
        match ins.b {
            Operand::St(i) => self.fpu[i as usize],
            other => self.sf(other),
        }
    }

    /// Port of `Transcript.execute`.  Returns the signed 32-bit return value.
    pub fn execute(&mut self, max_steps: u64) -> i32 {
        loop {
            if self.steps >= max_steps {
                panic!("loop guard exceeded at {:#x}", ASM_PC[self.pc]);
            }
            self.steps += 1;
            let ins = self.prog.instrs[self.pc];
            let mut next = ins.next;
            match ins.op {
                Op::Ret => {
                    let v = self.reg[R_EAX];
                    return v as i32;
                }
                op @ (Op::Jmp
                | Op::Je
                | Op::Jne
                | Op::Jl
                | Op::Jle
                | Op::Jge
                | Op::Jp
                | Op::Jnp) => {
                    if self.taken(op) {
                        next = ins.jump;
                    }
                }
                Op::Mov => {
                    let v = self.get(ins.b);
                    self.put(ins.a, v);
                }
                Op::Lea => {
                    let addr = match ins.b {
                        Operand::Mem(a) => a,
                        _ => panic!("bad lea source"),
                    };
                    let v = self.eval_addr(addr);
                    self.put(ins.a, v);
                }
                Op::Push => {
                    let v = self.get(ins.a);
                    self.reg[R_ESP] = self.reg[R_ESP].wrapping_sub(4);
                    self.mem.w32(self.reg[R_ESP], v);
                }
                Op::Pop => {
                    let v = self.mem.r32(self.reg[R_ESP]);
                    self.reg[R_ESP] = self.reg[R_ESP].wrapping_add(4);
                    self.put(ins.a, v);
                }
                Op::Xor => {
                    let x = self.get(ins.a);
                    let y = self.get(ins.b);
                    let v = x ^ y;
                    self.put(ins.a, v);
                    self.compare(v, v, false, 32);
                }
                op @ (Op::Cmp | Op::Test) => {
                    let x = self.get(ins.a);
                    let y = self.get(ins.b);
                    self.compare(x, y, op == Op::Cmp, if ins.byte_op { 8 } else { 32 });
                }
                op @ (Op::Add | Op::Sub | Op::And | Op::Shl | Op::Shr) => {
                    let x = self.get(ins.a);
                    let y = self.get(ins.b);
                    let v: u32 = match op {
                        Op::Add => x.wrapping_add(y),
                        Op::Sub => x.wrapping_sub(y),
                        Op::And => x & y,
                        Op::Shl => x.wrapping_shl(y & 31),
                        _ => x.wrapping_shr(y & 31),
                    };
                    self.put(ins.a, v);
                    match op {
                        Op::Sub => self.compare(x, y, true, 32),
                        Op::Add => {
                            // CF deliberately left untouched, as in the reference.
                            self.zf = v == 0;
                            self.sf_flag = (v & 0x8000_0000) != 0;
                            self.pf = (v as u8).count_ones() % 2 == 0;
                            self.of = ((!(x ^ y)) & (x ^ v) & 0x8000_0000) != 0;
                        }
                        _ => self.compare(v, v, false, 32),
                    }
                }
                op @ (Op::Inc | Op::Dec | Op::Neg) => {
                    let x = self.get(ins.a);
                    let v: u32 = match op {
                        Op::Inc => x.wrapping_add(1),
                        Op::Dec => x.wrapping_sub(1),
                        _ => x.wrapping_neg(),
                    };
                    self.put(ins.a, v);
                    if op == Op::Neg {
                        self.compare(0, x, true, 32);
                    } else {
                        self.zf = v == 0;
                        self.sf_flag = (v & 0x8000_0000) != 0;
                        self.pf = (v as u8).count_ones() % 2 == 0;
                        self.of = x
                            == if op == Op::Inc {
                                0x7fff_ffff
                            } else {
                                0x8000_0000
                            };
                    }
                }
                Op::Fld => {
                    if ins.fld_dup {
                        let copy = self.fpu[0];
                        self.fpu.insert(0, copy);
                    } else {
                        let v = self.sf(ins.a);
                        self.fpu.insert(0, v);
                    }
                }
                Op::Fst | Op::Fstp => {
                    let top = self.fpu[0];
                    if !ins.fst_skip {
                        self.store_f32(ins.a, top);
                    }
                    if ins.op == Op::Fstp {
                        self.fpu.remove(0);
                    }
                }
                op @ (Op::Fcom | Op::Fcomp | Op::Fcompp) => {
                    let other = self.float_src(&ins);
                    let top = self.fpu[0];
                    self.float_cmp(top, other);
                    if op == Op::Fcomp || op == Op::Fcompp {
                        self.fpu.remove(0);
                    }
                    if op == Op::Fcompp {
                        self.fpu.remove(0);
                    }
                }
                op @ (Op::Fmul | Op::Fdiv) => {
                    let other = self.float_src(&ins);
                    let top = self.fpu[0];
                    if op == Op::Fmul {
                        self.fpu[0] = top * other;
                    } else if other == 0.0 {
                        self.fpu[0] = if top == 0.0 {
                            f64::NAN
                        } else {
                            f64::INFINITY.copysign(top * (1.0f64).copysign(other))
                        };
                    } else {
                        self.fpu[0] = top / other;
                    }
                }
                Op::Fnstsw => {
                    let status = self.status;
                    self.put(ins.a, status);
                }
            }
            if self.fpu.len() > self.max_fpu_depth {
                self.max_fpu_depth = self.fpu.len();
            }
            match next {
                Some(idx) => self.pc = idx as usize,
                None => panic!("bad instruction target at {:#x}", ASM_PC[self.pc]),
            }
        }
    }
}

/// Port of `transcribe()`: run the routine and return (rc, state, spectrum).
pub fn transcribe(
    state: &[u8],
    spectrum: &[u8],
    mode: i32,
    prog: &Program,
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut cpu = Transcript::new(state, spectrum, mode, prog);
    let rc = cpu.execute(50_000);
    (rc, cpu.state(), cpu.spectrum())
}
