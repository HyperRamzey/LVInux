//! A DXIL module and its LLVM 3.7 bitcode, written with unabbreviated
//! records only (the format DXIL fixes; codes from LLVM's `LLVMBitCodes.h`).
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

use std::collections::{BTreeMap, HashMap};

pub mod census;
pub mod opt;

#[cfg(test)]
thread_local! {
    /// Tests: what the modules written on this thread serialised, as their
    /// records were built: the PARAMATTR group payloads, and every `BINARY`
    /// record's `(opcode, fast-math flags, operand count)`. Written modules
    /// are the only place these can be read back (there is no bitcode reader).
    static WRITTEN_RECORDS: std::cell::RefCell<(Vec<Vec<u64>>, Vec<(u64, u8, usize)>)> =
        const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

/// Tests only: [`WRITTEN_RECORDS`] of this thread, emptied.
#[cfg(test)]
pub(crate) fn take_written_records() -> (Vec<Vec<u64>>, Vec<(u64, u8, usize)>) {
    WRITTEN_RECORDS.with(|r| std::mem::take(&mut *r.borrow_mut()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

/// What the lowering made an instruction for, where it says so (counted by
/// [`census`], nothing else reads it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tag {
    /// The select that keeps a register's old value in lanes a guard masks.
    Guard,
    /// An index clamp the translation adds (the console has none).
    Clamp,
    /// The iteration counter and limit test the translation adds to a loop.
    Counter,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
    Float,
    Double,
    /// Pointee and address space.
    Ptr(Ty, u32),
    Struct(Option<String>, Vec<Ty>),
    Array(u32, Ty),
    Func(Ty, Vec<Ty>),
}

/// A value: a global variable, a function, a module constant, or an
/// instruction result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Global(u32),
    Func(u32),
    Const(u32),
    Inst(u32),
}

/// A global variable declaration (thread-group shared memory).
struct Global {
    name: String,
    ty: Ty,
    /// Its pointer type.
    ptr: Ty,
    space: u32,
    /// An internal constant with this initialiser (a constant table).
    init: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

/// LLVM binary opcodes (the same codes serve the float forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    UDiv = 3,
    SDiv = 4,
    URem = 5,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

/// `atomicrmw` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rmw {
    Xchg = 0,
    Add = 1,
    // (no Sub = 2: DXIL has no atomic subtraction, and the card's compiler
    // refuses one on LDS; see Lower::lds_sub)
    And = 3,
    Or = 5,
    Xor = 6,
    Max = 7,
    Min = 8,
    UMax = 9,
    UMin = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    Trunc = 0,
    ZExt = 1,
    SExt = 2,
    FpToUi = 3,
    FpToSi = 4,
    UiToFp = 5,
    SiToFp = 6,
    /// 32- to 64-bit float: a plain double operation, unlike the integer conversions to
    /// doubles (which need the double extensions flag). The paired form's exact 64-bit float
    /// sums (`lower/paired.rs`).
    FpExt = 8,
    Bitcast = 11,
}

/// Compare predicates: floats 0-15, integers 32-41.
pub(crate) mod pred {
    pub const FALSE: u8 = 0;
    pub const OEQ: u8 = 1;
    pub const OGT: u8 = 2;
    pub const OGE: u8 = 3;
    pub const OLT: u8 = 4;
    pub const OLE: u8 = 5;
    // Not emitted: the AMD D3D12 driver treats it as UNE, so `v_cmp_lg`
    // lowers as OLT | OGT instead.
    #[allow(dead_code)]
    pub const ONE: u8 = 6;
    pub const ORD: u8 = 7;
    pub const UNO: u8 = 8;
    pub const UEQ: u8 = 9;
    pub const UGT: u8 = 10;
    pub const UGE: u8 = 11;
    pub const ULT: u8 = 12;
    pub const ULE: u8 = 13;
    pub const UNE: u8 = 14;
    pub const TRUE: u8 = 15;
    pub const EQ: u8 = 32;
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
}

#[derive(Debug, Clone)]
enum Op {
    Bin(Bin, V, V),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    /// Filled in later: (value, block).
    Phi(Vec<(V, usize)>),
    /// `getelementptr` over the pointee type, from a pointer.
    Gep(Ty, V, Vec<V>),
    Load(V),
    /// A group-shared load the wait loop must repeat. Not folded with an earlier load.
    VolatileLoad(V),
    /// Pointer, value.
    Store(V, V),
    AtomicRmw(Rmw, V, V),
    /// Pointer, expected, new; returns `{i32, i1}`.
    CmpXchg(V, V, V),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
    /// LLVM 3.7 fast-math flags on a floating-point `Bin` (0: none). Written
    /// only for a `Float` result ([`Module::bin_flags`]; this module has no
    /// `half` type, f16 values travelling in i32 lanes).
    flags: u8,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

/// Function attributes of a `dx.op` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
    ReadOnly = 3,
    /// Barriers.
    NoDuplicate = 4,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: HashMap<TypeDef, u32>,
    consts: Vec<(Ty, Const)>,
    const_ids: HashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: HashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
    /// See [`Tag`]: by instruction.
    tags: HashMap<u32, Tag>,
    /// A block that was closed by a meet: later instructions aimed at it belong in the continuation.
    redirect: HashMap<usize, usize>,
    /// `fp32-denorm-mode` for the entry's attribute group ([`super::f32_denorm`]);
    /// none writes no attribute, leaving the driver to pick, as before.
    pub f32_denorm: Option<&'static str>,
}

impl Module {
    /// Remap mesh signature IDs after linking and erase stores to unconsumed outputs.
    pub(super) fn link_signature_ops(
        &mut self,
        vertices: &[Option<(u32, u8)>],
        prims: &[Option<(u32, u8)>],
        inputs: &[Option<(u32, u8)>],
    ) {
        let mut removed = vec![false; self.insts.len()];
        for (id, drop_op) in removed.iter_mut().enumerate() {
            let Op::Call(f, args) = &self.insts[id].op else { continue };
            let name = &self.funcs[*f as usize].name;
            let map = if name.starts_with("dx.op.storeVertexOutput.") {
                vertices
            } else if name.starts_with("dx.op.storePrimitiveOutput.") {
                prims
            } else if name.starts_with("dx.op.loadInput.") || name.starts_with("dx.op.attributeAtVertex.") {
                inputs
            } else {
                continue;
            };
            let old = self.int_value(args[1]).expect("constant signature id") as usize;
            let column = self.int_value(args[3]).expect("constant signature column") as u8;
            if let Some((new, width)) = map[old] && column < width {
                let new = self.i32(new);
                if let Op::Call(_, args) = &mut self.insts[id].op {
                    args[1] = new;
                }
            } else {
                *drop_op = true;
            }
        }
        for block in &mut self.blocks {
            block.body.retain(|&id| !removed[id as usize]);
        }
    }

    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = self.types.len() as u32;
        self.types.push(def.clone());
        self.type_ids.insert(def, t);
        Ty(t)
    }

    pub fn void(&mut self) -> Ty {
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        self.ty(TypeDef::Int(bits))
    }
    pub fn float(&mut self) -> Ty {
        self.ty(TypeDef::Float)
    }
    pub fn double(&mut self) -> Ty {
        self.ty(TypeDef::Double)
    }
    pub fn ptr(&mut self, to: Ty) -> Ty {
        self.ty(TypeDef::Ptr(to, 0))
    }
    pub fn ptr_in(&mut self, to: Ty, space: u32) -> Ty {
        self.ty(TypeDef::Ptr(to, space))
    }
    pub fn array(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(n, of))
    }
    pub fn named_struct(&mut self, name: &str, fields: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Struct(Some(name.into()), fields))
    }
    pub fn func_ty(&mut self, ret: Ty, params: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(ret, params))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, ty: Ty, c: Const) -> V {
        if let Some(&i) = self.const_ids.get(&(ty, c.clone())) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push((ty, c.clone()));
        self.const_ids.insert((ty, c), i);
        V::Const(i)
    }

    pub fn int_const(&mut self, ty: Ty, v: i64) -> V {
        self.constant(ty, Const::Int(v))
    }
    pub fn i32(&mut self, v: u32) -> V {
        let t = self.int(32);
        self.int_const(t, i64::from(v as i32))
    }
    pub fn i8(&mut self, v: u8) -> V {
        let t = self.int(8);
        self.int_const(t, i64::from(v as i8))
    }
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
    }
    pub fn f32(&mut self, bits: u32) -> V {
        let t = self.float();
        self.constant(t, Const::Float(bits))
    }
    pub fn undef(&mut self, ty: Ty) -> V {
        self.constant(ty, Const::Undef)
    }
    /// A constant struct or array of constants.
    pub fn aggregate(&mut self, ty: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|f| match f {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(ty, Const::Aggregate(ids))
    }

    /// The value of an integer constant; `None` for anything else.
    pub fn int_value(&self, v: V) -> Option<i64> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn call_args<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [V]> {
        self.insts.iter().filter_map(move |inst| match &inst.op {
            Op::Call(f, args) if self.funcs[*f as usize].name == name => Some(args.as_slice()),
            _ => None,
        })
    }

    /// Whether `v` is the result of a call of `name`. A value past the
    /// instructions (only a test can hold one) is not a call.
    #[cfg(test)]
    pub(super) fn is_call(&self, v: V, name: &str) -> bool {
        let V::Inst(i) = v else { return false };
        let Some(inst) = self.insts.get(i as usize) else {
            return false;
        };
        let Op::Call(f, _) = &inst.op else {
            return false;
        };
        self.funcs.get(*f as usize).is_some_and(|f| f.name == name)
    }

    /// The operation `v` was made by, with its operands.
    #[cfg(test)]
    pub(super) fn bin_operands(&self, v: V) -> Option<(Bin, V, V)> {
        let V::Inst(i) = v else { return None };
        match self.insts.get(i as usize)?.op {
            Op::Bin(op, a, b) => Some((op, a, b)),
            _ => None,
        }
    }

    /// How many comparisons with predicate `pred` the module made (a test's look at a
    /// computed carry or mask).
    #[cfg(test)]
    pub(super) fn cmp_count(&self, pred: u8) -> usize {
        self.insts
            .iter()
            .filter(|i| matches!(&i.op, Op::Cmp(p, _, _) if *p == pred))
            .count()
    }

    /// How many binary operations `op` the module made.
    #[cfg(test)]
    pub(super) fn bin_count(&self, op: Bin) -> usize {
        self.insts
            .iter()
            .filter(|i| matches!(&i.op, Op::Bin(o, _, _) if *o == op))
            .count()
    }

    /// Whether `v` is computed from a value masked with `!3` (a test's look at an address).
    #[cfg(test)]
    pub(super) fn clears_low_bits(&self, v: V) -> bool {
        let V::Inst(i) = v else { return false };
        match &self.insts[i as usize].op {
            Op::Bin(Bin::And, _, b) if self.int_value(*b) == Some(-4) => true,
            Op::Bin(_, a, b) => self.clears_low_bits(*a) || self.clears_low_bits(*b),
            _ => false,
        }
    }

    /// Evaluate the integer address arithmetic of a synthetic test shader with known user data.
    #[cfg(test)]
    pub(super) fn address_value(&self, v: V, user: &[u32]) -> Option<u32> {
        if let Some(n) = self.int_value(v) {
            return Some(n as u32);
        }
        let V::Inst(i) = v else { return None };
        let eval = |v| self.address_value(v, user);
        match &self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                let (a, b) = (eval(*a)?, eval(*b)?);
                Some(match op {
                    Bin::Add => a.wrapping_add(b),
                    Bin::Shl => a.wrapping_shl(b),
                    Bin::LShr => a.wrapping_shr(b),
                    Bin::AShr => (a as i32).wrapping_shr(b) as u32,
                    Bin::And => a & b,
                    _ => return None,
                })
            }
            Op::Extract(V::Inst(i), dword) => {
                let Op::Call(f, args) = &self.insts[*i as usize].op else {
                    return None;
                };
                if self.funcs[*f as usize].name != "dx.op.cbufferLoadLegacy.i32" {
                    return None;
                }
                let row = self.int_value(args[2])? as usize;
                user.get(4 * row + *dword as usize).copied()
            }
            Op::Call(f, args)
                if self.funcs[*f as usize].name == "dx.op.binary.i32"
                    && self.int_value(args[0]) == Some(40) =>
            {
                Some(eval(args[1])?.min(eval(args[2])?))
            }
            _ => None,
        }
    }

    /// Gives constant `old` the content of `new` (both stay valid).
    pub fn replace_const(&mut self, old: V, new: V) {
        if let (V::Const(o), V::Const(n)) = (old, new) {
            self.consts[o as usize] = self.consts[n as usize].clone();
        }
    }

    /// A function declaration (or `main` with `body`), found by name.
    pub fn function(&mut self, name: &str, ty: Ty, attr: Option<Attr>, body: bool) -> V {
        if let Some(&i) = self.func_ids.get(name) {
            return V::Func(i);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty,
            attr,
            body,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    /// An external global of type `ty` in address space `space` (DXIL
    /// declares thread-group shared memory this way).
    pub fn global(&mut self, name: &str, ty: Ty, space: u32) -> V {
        let ptr = self.ptr_in(ty, space);
        self.globals.push(Global {
            name: name.into(),
            ty,
            ptr,
            space,
            init: None,
        });
        V::Global(self.globals.len() as u32 - 1)
    }

    /// An internal constant global initialised with the constant `init`.
    pub fn constant_global(&mut self, name: &str, init: V) -> V {
        let V::Const(i) = init else {
            panic!("a global initialised with a non-constant")
        };
        let ty = self.consts[i as usize].0;
        let g = self.global(name, ty, 0);
        if let V::Global(n) = g {
            self.globals[n as usize].init = Some(i);
        }
        g
    }

    /// Notes what instruction `v` is for (see [`Tag`]); only when modules
    /// are counted.
    pub fn tag(&mut self, v: V, tag: Tag) {
        if let V::Inst(i) = v
            && census::enabled()
        {
            self.tags.insert(i, tag);
        }
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Global(i) => self.globals[i as usize].ptr,
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(i) => self.insts[i as usize].ty,
            V::Func(i) => {
                let t = self.funcs[i as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|t| Ty(*t))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn follow(&self, mut block: usize) -> usize {
        for _ in 0..64 {
            match self.redirect.get(&block) {
                Some(&next) if next != block => block = next,
                _ => break,
            }
        }
        block
    }

    /// Instructions aimed at `from` after this belong in `to` (a meet closed `from`).
    pub fn continues(&mut self, from: usize, to: usize) {
        self.redirect.insert(from, to);
    }

    fn push(&mut self, block: usize, ty: Ty, op: Op) -> V {
        let block = self.follow(block);
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op, flags: 0 });
        // Terminators are kept apart, so a block can still grow at its end.
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, op: Bin, a: V, b: V) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b))
    }

    /// [`Self::bin`] with LLVM fast-math flags on the result ([`super::fast_math`]).
    pub fn bin_flags(&mut self, block: usize, op: Bin, a: V, b: V, flags: u8) -> V {
        let v = self.bin(block, op, a, b);
        if flags != 0 {
            self.set_flags(v, flags);
        }
        v
    }

    /// Sets (or clears, with 0) the fast-math flags of an instruction.
    pub fn set_flags(&mut self, v: V, flags: u8) {
        if let V::Inst(i) = v {
            self.insts[i as usize].flags = flags;
        }
    }
    pub fn cast(&mut self, block: usize, op: Cast, v: V, to: Ty) -> V {
        self.push(block, to, Op::Cast(op, v))
    }
    pub fn cmp(&mut self, block: usize, pred: u8, a: V, b: V) -> V {
        let t = self.int(1);
        self.push(block, t, Op::Cmp(pred, a, b))
    }
    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let ty = self.type_of(t);
        self.push(block, ty, Op::Select(c, t, f))
    }
    pub fn extract(&mut self, block: usize, agg: V, index: u32) -> V {
        let ty = match &self.types[self.type_of(agg).0 as usize] {
            TypeDef::Struct(_, f) => f[index as usize],
            TypeDef::Array(_, t) => *t,
            t => panic!("extractvalue from {t:?}"),
        };
        self.push(block, ty, Op::Extract(agg, index))
    }
    pub fn call(&mut self, block: usize, f: V, args: Vec<V>) -> V {
        let V::Func(i) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(ret, _) = self.types[self.funcs[i as usize].ty.0 as usize] else {
            unreachable!()
        };
        self.push(block, ret, Op::Call(i, args))
    }
    /// A phi at the top of `block`; incoming values come with [`Module::set_phi`].
    pub fn phi(&mut self, block: usize, ty: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty,
            op: Op::Phi(Vec::new()),
            flags: 0,
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    /// The address of element `index` of the array `ptr` points to.
    pub fn element(&mut self, block: usize, ptr: V, index: V) -> V {
        let TypeDef::Ptr(arr, space) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("element of a non-pointer")
        };
        let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
            panic!("element of a non-array")
        };
        let ty = self.ptr_in(elem, space);
        let zero = self.i32(0);
        self.push(block, ty, Op::Gep(arr, ptr, vec![zero, index]))
    }
    pub fn load(&mut self, block: usize, ptr: V) -> V {
        let TypeDef::Ptr(ty, _) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, ty, Op::Load(ptr))
    }
    /// A load the optimiser and the driver must not lift out of a wait loop.
    pub fn load_volatile(&mut self, block: usize, ptr: V) -> V {
        let TypeDef::Ptr(ty, _) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, ty, Op::VolatileLoad(ptr))
    }
    pub fn store(&mut self, block: usize, ptr: V, value: V) {
        let void = self.void();
        self.push(block, void, Op::Store(ptr, value));
    }
    pub fn atomic(&mut self, block: usize, op: Rmw, ptr: V, value: V) -> V {
        let ty = self.type_of(value);
        self.push(block, ty, Op::AtomicRmw(op, ptr, value))
    }
    /// The old value of a compare-exchange.
    pub fn cmpxchg(&mut self, block: usize, ptr: V, expected: V, new: V) -> V {
        let (i32t, i1) = (self.type_of(new), self.int(1));
        let pair = self.ty(TypeDef::Struct(None, vec![i32t, i1]));
        let r = self.push(block, pair, Op::CmpXchg(ptr, expected, new));
        self.extract(block, r, 0)
    }

    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(i) = phi else { panic!() };
        self.insts[i as usize].op = Op::Phi(incoming);
    }
    pub fn terminate(&mut self, block: usize, t: Term) {
        self.blocks[block].term = Some(t);
    }

    /// `LVINUX_JOIN_EDGES` (off by default, [`super::join_edges`]):
    /// [`Self::skip_empty_edges`] where the translator asks for it. `shader::Shader::finish`
    /// calls this before [`Self::single_latches`].
    pub fn maybe_skip_empty_edges(&mut self) {
        if super::join_edges() {
            self.skip_empty_edges();
        }
    }

    /// `LVINUX_JOIN_EDGES` (off by default, [`super::join_edges`]): a block with no phi and no
    /// instruction that only jumps on -- the lowering gives every forward edge into a join a
    /// block of its own for what it computes on that edge, and most stay empty -- is left out:
    /// the block before it goes straight on and the target's phis name that block. A loop whose
    /// exits all lead to one join then has one exit block, as DXC's code has, not one empty
    /// block per exit, which the AMD compiler joined behind per-lane flags (144 -> 72 VGPRs,
    /// 96 -> 45). Not where the block before already reaches the target (its two sides would
    /// become one block with two values), nor for the entry. Exact: no instruction moves. A
    /// block left out keeps no way in, so [`Self::write`] (laid out from the entry) leaves it
    /// out; its terminator is cleared rather than made a return, so the return split and unify
    /// never see it. Ported from larp ca64b8f (`LARP_JOIN_EDGES`; verified at FETCH_HEAD
    /// bb5ca5b).
    pub fn skip_empty_edges(&mut self) {
        let n = self.blocks.len();
        let reached = {
            let mut seen = vec![false; n];
            let mut stack = Vec::new();
            if n > 0 {
                seen[0] = true;
                stack.push(0usize);
            }
            while let Some(b) = stack.pop() {
                for &s in self.successors(b).iter() {
                    if !seen[s] {
                        seen[s] = true;
                        stack.push(s);
                    }
                }
            }
            seen
        };
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in (0..n).filter(|&b| reached[b]) {
            for &s in self.successors(b).iter() {
                preds[s].push(b);
            }
        }
        for t in 1..n {
            if !reached[t] || !self.blocks[t].phis.is_empty() || !self.blocks[t].body.is_empty() {
                continue;
            }
            let Some(Term::Br(target)) = self.blocks[t].term else {
                continue;
            };
            let [p] = preds[t][..] else { continue };
            if target == t || p == t || self.successors(p).contains(&target) {
                continue;
            }
            retarget(&mut self.blocks[p].term, t, target);
            for &id in &self.blocks[target].phis {
                if let Op::Phi(incoming) = &mut self.insts[id as usize].op {
                    for (_, from) in incoming.iter_mut() {
                        if *from == t {
                            *from = p;
                        }
                    }
                }
            }
            // (no way in: the layout in `write` starts at the entry, so the block is left out)
            preds[t].clear();
            if let Some(k) = preds[target].iter().position(|&q| q == t) {
                preds[target][k] = p;
            }
            self.blocks[t].term = None;
        }
    }

    /// Gives every loop header one back edge and every block at most one.
    ///
    /// vkd3d-proton's dxil-spirv conversion treats any additional edge as a
    /// forward edge and can then recurse indefinitely over the cycle it
    /// creates. Multiple edges into one header join in a new latch, including
    /// their phi values. If one block branches back to nested headers, its
    /// outer edge gets a dedicated latch and the block stays the inner loop's
    /// exiting latch, as in DXC output.
    ///
    /// Adapted from powplusplus's 364c1bc and desplmfao's 91e3bdf in
    /// Marvisak/VIctory#2309 (head ec845d633b47e4f98789a8f0353c172f3070d942).
    pub fn single_latches(&mut self) {
        let n = self.blocks.len();
        if n == 0 {
            return;
        }
        // Depth-first from the entry: an edge to a block still on the stack
        // is a back edge (the control flow is reducible).
        let mut state = vec![0u8; n];
        let mut stack = vec![(0usize, 0usize)];
        state[0] = 1;
        // When each block was reached: an outer loop's header before its
        // inner loops' headers.
        let mut reached = vec![0; n];
        let mut next = 1;
        let mut latches: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            let succ = self.successors(b);
            if k < succ.len() {
                top.1 += 1;
                let t = succ[k];
                match state[t] {
                    0 => {
                        state[t] = 1;
                        reached[t] = next;
                        next += 1;
                        stack.push((t, 0));
                    }
                    1 => latches.entry(t).or_default().push(b),
                    _ => {}
                }
            } else {
                state[b] = 2;
                stack.pop();
            }
        }

        // Back edges left as they are: (latch, header).
        let mut kept = Vec::new();
        for (header, mut from) in latches {
            from.sort_unstable();
            from.dedup();
            if let [b] = from[..] {
                kept.push((b, reached[header], header));
            }
            if from.len() < 2 {
                continue;
            }
            let latch = self.new_block();
            for &b in &from {
                self.redirect(b, header, latch);
            }
            self.blocks[latch].term = Some(Term::Br(header));
            for id in self.blocks[header].phis.clone() {
                let Op::Phi(incoming) = self.insts[id as usize].op.clone() else {
                    continue;
                };
                let ty = self.insts[id as usize].ty;
                let (back, mut rest): (Vec<_>, Vec<_>) =
                    incoming.into_iter().partition(|(_, b)| from.contains(b));
                if back.is_empty() {
                    continue;
                }
                let joined = self.phi(latch, ty);
                self.set_phi(joined, back);
                rest.push((joined, latch));
                self.insts[id as usize].op = Op::Phi(rest);
            }
        }

        // A block has two successors, so at most one pair per block. Move
        // the edge to the outer header (reached first).
        kept.sort_unstable();
        for pair in kept.windows(2) {
            let [(b, _, header), (also, ..)] = *pair else {
                unreachable!()
            };
            if b != also {
                continue;
            }
            let latch = self.new_block();
            self.redirect(b, header, latch);
            self.blocks[latch].term = Some(Term::Br(header));
            for &id in &self.blocks[header].phis {
                if let Op::Phi(incoming) = &mut self.insts[id as usize].op {
                    for (_, from) in incoming.iter_mut().filter(|(_, from)| *from == b) {
                        *from = latch;
                    }
                }
            }
        }
    }

    fn successors(&self, b: usize) -> Succs {
        successors(self.blocks[b].term)
    }

    /// Makes `b`'s edges to `from` go to `to`.
    fn redirect(&mut self, b: usize, from: usize, to: usize) {
        retarget(&mut self.blocks[b].term, from, to);
    }

    pub fn md_str(&mut self, s: &str) -> Md {
        self.mds.push(MdDef::Str(s.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let ty = self.type_of(v);
        self.mds.push(MdDef::Value(ty, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, ops: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(ops));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    /// Which instructions are written: every body instruction, the branch
    /// conditions, and whatever they read, transitively (a phi nothing reads
    /// is dropped). A worklist visits each instruction once, so a long chain
    /// of merges costs one pass, not one pass per merge.
    fn live(&self, blocks: &[Block]) -> Vec<bool> {
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for b in blocks {
            for &i in &b.body {
                mark(&mut live, &mut work, V::Inst(i));
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        live
    }

    /// Each block's terminator, for tests of the structural passes.
    #[cfg(test)]
    pub(crate) fn block_terms(&self) -> Vec<Option<Term>> {
        self.blocks.iter().map(|b| b.term).collect()
    }

    #[cfg(test)]
    pub(crate) fn cmp_preds(&self) -> Vec<u8> {
        self.insts
            .iter()
            .filter_map(|i| {
                if let Op::Cmp(p, ..) = &i.op {
                    Some(*p)
                } else {
                    None
                }
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn select_count(&self) -> usize {
        self.insts
            .iter()
            .filter(|i| matches!(i.op, Op::Select(..)))
            .count()
    }

    #[cfg(test)]
    pub(crate) fn select_operands(&self, v: V) -> Option<(V, V, V)> {
        let V::Inst(i) = v else {
            return None;
        };
        match self.insts.get(i as usize)?.op {
            Op::Select(c, t, f) => Some((c, t, f)),
            _ => None,
        }
    }

    /// A PHI's incoming `(value, from)` record, for tests of the loop wiring.
    #[cfg(test)]
    pub(crate) fn phi_incoming(&self, v: V) -> Option<&[(V, usize)]> {
        let V::Inst(i) = v else {
            return None;
        };
        match &self.insts.get(i as usize)?.op {
            Op::Phi(incoming) => Some(incoming.as_slice()),
            _ => None,
        }
    }

    /// A comparison's predicate and operands.
    #[cfg(test)]
    pub(crate) fn cmp_operands(&self, v: V) -> Option<(u8, V, V)> {
        let V::Inst(i) = v else {
            return None;
        };
        match self.insts.get(i as usize)?.op {
            Op::Cmp(p, a, b) => Some((p, a, b)),
            _ => None,
        }
    }

    /// The block whose PHIs or body hold `v`: an instruction's defining block.
    #[cfg(test)]
    pub(crate) fn defining_block(&self, v: V) -> Option<usize> {
        let V::Inst(i) = v else {
            return None;
        };
        self.blocks
            .iter()
            .position(|b| b.phis.contains(&i) || b.body.contains(&i))
    }

    /// The calls a block's body holds: each call's function name and arguments.
    #[cfg(test)]
    pub(crate) fn block_calls(&self, block: usize) -> Vec<(&str, &[V])> {
        self.blocks[block]
            .body
            .iter()
            .filter_map(|&i| match &self.insts[i as usize].op {
                Op::Call(f, args) => Some((self.funcs[*f as usize].name.as_str(), args.as_slice())),
                _ => None,
            })
            .collect()
    }

    /// The module as bitcode.
    ///
    /// The block structure is normalised first for the shapes dxil-spirv's
    /// structuriser mishandles (see [`Module::normalized_blocks`]).
    pub fn write(&self) -> Vec<u8> {
        self.write_blocks(&self.normalized_blocks())
    }

    /// The blocks [`Module::write`] serialises: every return is split per
    /// incoming edge, then all returns reconverge on one block.
    ///
    /// Order matters. [`Module::split_returns`] runs first so a shared empty
    /// return is separated per edge; [`Module::unify_returns`] then redirects
    /// every return block at one appended block. A shared empty return the
    /// split has separated stays separated: the unify only rewrites
    /// terminators and appends one block, never an edge back into an existing
    /// one. Unify first would instead count the authored shared return once,
    /// leave it alone, and any return blocks it did merge would be an empty
    /// return with several predecessors for the split to separate again,
    /// undoing it.
    fn normalized_blocks(&self) -> Vec<Block> {
        Self::unify_returns(&self.split_returns())
    }

    /// A copy of the blocks with every return moved away from a block a loop
    /// can merge into.
    ///
    /// The structuriser (pin 8434b06) takes a loop's single exit as its merge
    /// block and drops a `ret void` there, leaving a SPIR-V block that ends in
    /// `OpFunctionEnd` with no `OpReturn`: spirv-val rejects it and NVIDIA's
    /// compiler traps on it. A return one branch further on is not a merge
    /// target, so each returning block gets a successor that returns. A shared
    /// empty return block, one `ret void` that several sibling loops exit to,
    /// is worse: the structuriser transposes only the innermost loop's exit to
    /// a return and leaves the others' synthetic merge without a terminator.
    /// Its predecessors each get a pure return of their own and the shared
    /// block is left unreachable, dropped by the layout; a returning block with
    /// body or phis keeps the plain split so its instructions stay. The entry
    /// block is never dropped and keeps it too.
    ///
    /// [`Term::Ret`] carries no value (every function returns void) and has no
    /// successors, so no phi input names a block whose edges changed.
    fn split_returns(&self) -> Vec<Block> {
        let mut blocks = self.blocks.clone();
        for b in 0..self.blocks.len() {
            if !matches!(blocks[b].term, Some(Term::Ret)) {
                continue;
            }
            if b != 0 && blocks[b].body.is_empty() && blocks[b].phis.is_empty() {
                // Raw terms are the graph: every `redirect` has already been
                // written into a terminator.
                let preds: Vec<usize> = (0..self.blocks.len())
                    .filter(|&p| successors(self.blocks[p].term).contains(&b))
                    .collect();
                if preds.len() > 1 {
                    // One pure return per incoming edge, in block order, so
                    // the edges into the former merge block never meet again.
                    for p in preds {
                        let ret = blocks.len();
                        blocks.push(Block {
                            term: Some(Term::Ret),
                            ..Block::default()
                        });
                        retarget(&mut blocks[p].term, b, ret);
                    }
                    continue;
                }
            }
            let ret = blocks.len();
            blocks.push(Block {
                term: Some(Term::Ret),
                ..Block::default()
            });
            blocks[b].term = Some(Term::Br(ret));
        }
        blocks
    }

    /// Every return reconverges on one new return block.
    ///
    /// dxil-spirv treats a return as the predecessor of its internal
    /// function-exit sentinel. With several returns and interleaved
    /// selection-merge scopes, `find_selection_merges` can promote an
    /// interleaved breaking selection into a fake loop whose common
    /// post-dominator is that sentinel, and `traverse` never emits EXIT: the
    /// SPIR-V holds `OpLoopMerge %EXIT` twice over an empty block with no
    /// terminator, which spirv-val rejects ("Block 'N[%EXIT]' is already a
    /// merge block for another header") and NVIDIA's compiler then segfaults
    /// on. One shared return block is a real block every path reaches, so the
    /// merge candidate the structuriser picks is one it emits. Functions with
    /// no return or one return are left unchanged.
    ///
    /// [`Term::Ret`] carries no value (every function returns void) and has no
    /// successors, so no phi can name a block whose edges changed; only
    /// terminators do.
    fn unify_returns(blocks: &[Block]) -> Vec<Block> {
        let rets: Vec<usize> = (0..blocks.len())
            .filter(|&b| matches!(blocks[b].term, Some(Term::Ret)))
            .collect();
        if rets.len() <= 1 {
            return blocks.to_vec();
        }
        let mut out = blocks.to_vec();
        let r = out.len();
        out.push(Block {
            term: Some(Term::Ret),
            ..Block::default()
        });
        for b in rets {
            out[b].term = Some(Term::Br(r));
        }
        out
    }

    fn write_blocks(&self, blocks: &[Block]) -> Vec<u8> {
        let mut w = Writer::default();
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        w.record(1, &[1]); // VERSION: relative value ids

        // Attribute groups 1-4 and one list per group; 5 the entry's float
        // denormal mode when one is asked for ([`Module::f32_denorm`]).
        let denorm = self.f32_denorm;
        w.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (id, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            let mut r = vec![id, 0xFFFF_FFFF];
            for &k in kinds {
                r.extend([0, k]);
            }
            #[cfg(test)]
            WRITTEN_RECORDS.with(|w| w.borrow_mut().0.push(r.clone()));
            w.record(3, &r);
        }
        if let Some(mode) = denorm {
            // A string attribute (kind 4): key, 0, value, 0.
            let mut r = vec![5, 0xFFFF_FFFF, 4];
            r.extend(chars("fp32-denorm-mode"));
            r.push(0);
            r.extend(chars(mode));
            r.push(0);
            #[cfg(test)]
            WRITTEN_RECORDS.with(|w| w.borrow_mut().0.push(r.clone()));
            w.record(3, &r);
        }
        w.exit();
        w.enter(PARAMATTR_BLOCK, 3);
        for id in 1..=if denorm.is_some() { 5 } else { 4 } {
            w.record(2, &[id]);
        }
        w.exit();

        w.enter(TYPE_BLOCK, 4);
        w.record(1, &[self.types.len() as u64]);
        for t in &self.types {
            match t {
                TypeDef::Void => w.record(2, &[]),
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Double => w.record(4, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => w.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => {
                    let mut r = vec![0];
                    r.extend(fields.iter().map(|f| u64::from(f.0)));
                    match name {
                        Some(n) => {
                            w.record(19, &chars(n));
                            w.record(20, &r);
                        }
                        None => w.record(18, &r),
                    }
                }
                TypeDef::Func(ret, params) => {
                    let mut r = vec![0, u64::from(ret.0)];
                    r.extend(params.iter().map(|p| u64::from(p.0)));
                    w.record(21, &r);
                }
            }
        }
        w.exit();

        w.record(2, &chars("dxil-ms-dx"));
        w.record(
            3,
            &chars(
                "e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        );
        let first_const = (self.globals.len() + self.funcs.len()) as u64;
        for g in &self.globals {
            // [type, address space << 2 | explicit type | constant, init id
            // + 1, linkage (external 0, internal 3), log2 alignment + 1,
            // section]
            let (constant, init, linkage) = match g.init {
                Some(i) => (1, first_const + u64::from(i) + 1, 3),
                None => (0, 0, 0),
            };
            w.record(
                7,
                &[
                    u64::from(g.ty.0),
                    u64::from(g.space) << 2 | 2 | constant,
                    init,
                    linkage,
                    3,
                    0,
                ],
            );
        }
        for f in &self.funcs {
            // [type, cc, isproto, linkage, paramattr, align, section,
            // visibility, gc, unnamed_addr, prologue, dllstorage, comdat, prefix]
            let attr = f.attr.map_or(0, |a| a as u64);
            w.record(
                8,
                &[
                    u64::from(f.ty.0),
                    0,
                    u64::from(!f.body),
                    0,
                    attr,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }

        // Value ids: globals, functions, constants, instructions.
        let globals = self.globals.len() as u32;
        let funcs = globals + self.funcs.len() as u32;
        let const_id = |i: u32| u64::from(funcs + i);
        w.enter(CONSTANTS_BLOCK, 4);
        let mut current = None;
        for (ty, c) in &self.consts {
            if current != Some(*ty) {
                w.record(1, &[u64::from(ty.0)]);
                current = Some(*ty);
            }
            match c {
                Const::Undef => w.record(3, &[]),
                Const::Int(v) => w.record(4, &[signed(*v)]),
                Const::Float(bits) => w.record(6, &[u64::from(*bits)]),
                Const::Aggregate(ids) => {
                    let r: Vec<u64> = ids.iter().map(|&i| const_id(i)).collect();
                    w.record(7, &r);
                }
            }
        }
        w.exit();

        // Phis nothing reads are left out (one register per phi makes many).
        let live = self.live(blocks);

        // Blocks are laid out in reverse postorder, so every block follows
        // its forward predecessors (drivers take a branch to an earlier
        // block for a loop's back edge).
        let succs = |b: usize| successors(blocks[b].term);
        let mut seen = vec![false; blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut pos = vec![u64::MAX; blocks.len()];
        for (n, &b) in post.iter().enumerate() {
            pos[b] = n as u64;
        }
        // An empty latch (only a branch back to its loop header) is folded
        // into its one predecessor, so the exiting block is the latch as in
        // DXC's loops; the AMD driver hangs on divergent loops otherwise.
        // Latch folding needs only the sole predecessor, if there is one.
        // Count duplicate edges too, just as for distinct predecessors.
        #[derive(Clone, Copy)]
        enum Predecessors {
            None,
            One(usize),
            Many,
        }
        let mut preds = vec![Predecessors::None; blocks.len()];
        let mut branches_back = vec![false; blocks.len()];
        for &b in &post {
            for &s in succs(b).iter() {
                preds[s] = match preds[s] {
                    Predecessors::None => Predecessors::One(b),
                    _ => Predecessors::Many,
                };
                branches_back[b] |= pos[s] <= pos[b];
            }
        }
        let mut fold = vec![None; blocks.len()];
        for &b in &post {
            let blk = &blocks[b];
            if let (Some(Term::Br(h)), Predecessors::One(p)) = (blk.term, preds[b])
                && pos[h] < pos[b]
                && blk.body.is_empty()
                && blk.phis.iter().all(|&i| !live[i as usize])
                && !succs(p).contains(&h)
                && !branches_back[p]
            {
                fold[b] = Some((p, h));
                branches_back[p] = true;
            }
        }
        post.retain(|&b| fold[b].is_none());
        let layout = post;
        pos.fill(u64::MAX);
        for (n, &b) in layout.iter().enumerate() {
            pos[b] = n as u64;
        }
        // Branch targets and phi blocks through folded latches.
        let target = |t: usize| fold[t].map_or(pos[t], |(_, h)| pos[h]);
        let from = |b: usize| fold[b].map_or(pos[b], |(p, _)| pos[p]);

        // Instruction value ids, in layout order.
        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut next = base;
        for b in layout.iter().map(|&b| &blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                if !self.is_void(self.insts[i as usize].ty) {
                    ids[i as usize] = next;
                    next += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Global(i) => i,
                V::Func(i) => globals + i,
                V::Const(i) => funcs + i,
                V::Inst(i) => {
                    let id = ids[i as usize];
                    assert_ne!(id, u32::MAX, "use of a void value");
                    id
                }
            }
        };

        w.enter(METADATA_BLOCK, 3);
        for m in &self.mds {
            match m {
                MdDef::Str(s) => w.record(1, &chars(s)),
                MdDef::Value(ty, v) => w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]),
                MdDef::Node(ops) => {
                    let r: Vec<u64> = ops
                        .iter()
                        .map(|o| o.map_or(0, |m| u64::from(m.0) + 1))
                        .collect();
                    w.record(3, &r);
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record(4, &chars(name));
            let r: Vec<u64> = nodes.iter().map(|m| u64::from(m.0)).collect();
            w.record(10, &r);
        }
        w.exit();
        // The metadata kinds an LLVM 3.7 module declares, as DXC writes them.
        w.enter(METADATA_BLOCK, 3);
        for (id, kind) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = vec![id as u64];
            r.extend(chars(kind));
            w.record(6, &r);
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, 4);
        let names = self.globals.iter().map(|g| &g.name);
        for (i, name) in names.chain(self.funcs.iter().map(|f| &f.name)).enumerate() {
            let mut r = vec![i as u64];
            r.extend(chars(name));
            w.record(1, &r);
        }
        w.exit();

        w.enter(FUNCTION_BLOCK, 4);
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        // The operands of variable-length records, reused across them.
        let mut r: Vec<u64> = Vec::new();
        for b in layout.iter().map(|&b| &blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b) => {
                        // Fast-math flags are written only on a floating-point result.
                        if inst.flags != 0
                            && matches!(self.types[inst.ty.0 as usize], TypeDef::Float)
                        {
                            #[cfg(test)]
                            WRITTEN_RECORDS.with(|w| {
                                w.borrow_mut().1.push((*op as u64, inst.flags, 4))
                            });
                            w.record(
                                2,
                                &[rel(*a), rel(*b), *op as u64, u64::from(inst.flags)],
                            );
                        } else {
                            #[cfg(test)]
                            WRITTEN_RECORDS.with(|w| w.borrow_mut().1.push((*op as u64, 0, 3)));
                            w.record(2, &[rel(*a), rel(*b), *op as u64]);
                        }
                    }
                    Op::Cast(op, v) => w.record(3, &[rel(*v), u64::from(inst.ty.0), *op as u64]),
                    Op::Cmp(p, a, b) => w.record(28, &[rel(*a), rel(*b), u64::from(*p)]),
                    Op::Select(c, t, f) => w.record(29, &[rel(*t), rel(*f), rel(*c)]),
                    Op::Extract(a, idx) => w.record(26, &[rel(*a), u64::from(*idx)]),
                    Op::Call(f, args) => {
                        r.clear();
                        r.extend([0, 1 << 15, u64::from(self.funcs[*f as usize].ty.0)]);
                        r.push(rel(V::Func(*f)));
                        r.extend(args.iter().map(|&a| rel(a)));
                        w.record(34, &r);
                    }
                    Op::Phi(incoming) => {
                        r.clear();
                        r.push(u64::from(inst.ty.0));
                        for &(v, b) in incoming {
                            r.push(signed(i64::from(inst_id) - i64::from(abs(v))));
                            r.push(from(b));
                        }
                        w.record(16, &r);
                    }
                    Op::Gep(ty, p, idx) => {
                        r.clear();
                        r.extend([0, u64::from(ty.0), rel(*p)]);
                        r.extend(idx.iter().map(|&i| rel(i)));
                        w.record(43, &r);
                    }
                    // Alignment 4 (log2 + 1), not volatile.
                    Op::Load(p) => w.record(20, &[rel(*p), u64::from(inst.ty.0), 3, 0]),
                    // The last field is the volatile bit: the wait must read again.
                    Op::VolatileLoad(p) => w.record(20, &[rel(*p), u64::from(inst.ty.0), 3, 1]),
                    Op::Store(p, v) => w.record(44, &[rel(*p), rel(*v), 3, 0]),
                    // Sequentially consistent, across threads.
                    Op::AtomicRmw(op, p, v) => {
                        w.record(38, &[rel(*p), rel(*v), *op as u64, 0, 6, 1])
                    }
                    Op::CmpXchg(p, c, n) => {
                        w.record(46, &[rel(*p), rel(*c), rel(*n), 0, 6, 1, 6, 0]);
                    }
                }
                if !self.is_void(inst.ty) {
                    inst_id += 1;
                }
            }
            match b.term.expect("unterminated block") {
                Term::Ret => w.record(10, &[]),
                Term::Br(t) => w.record(11, &[target(t)]),
                Term::CondBr(c, t, f) => {
                    let a = abs(c);
                    assert!(a < inst_id);
                    w.record(11, &[target(t), target(f), u64::from(inst_id - a)]);
                }
            }
        }
        w.exit();
        w.exit();
        w.finish()
    }
}

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

/// Calls `f` with every value `op` reads, in operand order.
fn for_each_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) | Op::VolatileLoad(v) => f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
        Op::Gep(_, p, idx) => {
            f(*p);
            idx.iter().copied().for_each(f);
        }
    }
}

/// A block's successors (at most two), without allocating.
struct Succs {
    to: [usize; 2],
    len: usize,
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

/// Makes `term`'s edges to `from` go to `to`.
fn retarget(term: &mut Option<Term>, from: usize, to: usize) {
    let redirect = |t: usize| if t == from { to } else { t };
    *term = match *term {
        Some(Term::Br(t)) => Some(Term::Br(redirect(t))),
        Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, redirect(t), redirect(f))),
        other => other,
    };
}

fn chars(s: &str) -> Vec<u64> {
    s.bytes().map(u64::from).collect()
}

/// LLVM's signed VBR operand: magnitude shifted left, sign in bit 0.
fn signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        (v.unsigned_abs() << 1) | 1
    }
}

/// The bitstream: little-endian 32-bit words filled from bit 0.
#[derive(Default)]
struct Writer {
    words: Vec<u32>,
    cur: u64,
    bits: u32,
    /// Per open block: abbreviation width, index of its length word.
    stack: Vec<(u32, usize)>,
}

impl Writer {
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    fn emit(&mut self, v: u64, width: u32) {
        // At most one word can fill: each emission starts with fewer than 32 bits.
        debug_assert!(width <= 32 && v >> width == 0);
        self.cur |= v << self.bits;
        self.bits += width;
        if self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        while v >= hi {
            self.emit(v & (hi - 1) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.words.push(self.cur as u32);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.emit(u64::from(x), 8);
        }
    }

    fn enter(&mut self, id: u64, width: u32) {
        self.emit(1, self.width()); // ENTER_SUBBLOCK
        self.vbr(id, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        self.words.push(0);
        self.stack.push((width, self.words.len()));
    }

    fn exit(&mut self) {
        self.emit(0, self.width()); // END_BLOCK
        self.align();
        let (_, start) = self.stack.pop().expect("open block");
        self.words[start - 1] = (self.words.len() - start) as u32;
    }

    /// An unabbreviated record.
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.vbr(o, 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbr_and_blocks() {
        let mut w = Writer::default();
        w.vbr(5, 6);
        w.vbr(100, 6); // two chunks: 100 = 0b1100100 -> 0b100100 | 32, then 3
        assert_eq!(w.cur, 5 | (0b10_0100 << 6) | (3 << 12));
        let mut w = Writer::default();
        w.enter(8, 3);
        w.record(1, &[1]);
        w.exit();
        let bytes = w.finish();
        // header word, length word, one record word, end word.
        assert_eq!(bytes.len() % 4, 0);
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 1);
        assert_eq!(signed(-3), 7);
        assert_eq!(signed(2), 4);
    }

    /// A value that names no instruction (only a test can hold one) is not a
    /// call: the check reads past the end without panicking.
    #[test]
    fn a_stale_value_is_not_a_call() {
        let mut m = Module::default();
        let void = m.void();
        let fty = m.func_ty(void, vec![]);
        let f = m.function("dx.op.test", fty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let call = m.call(b, f, vec![]);
        assert!(m.is_call(call, "dx.op.test"));
        assert!(!m.is_call(call, "dx.op.other"));
        assert!(!m.is_call(V::Inst(1), "dx.op.test"), "past the instructions");
        assert!(!m.is_call(V::Inst(u32::MAX), "dx.op.test"));
        assert!(!m.is_call(V::Const(0), "dx.op.test"));
    }

    /// A structured shader's shape: `stages` if/else diamonds in a row, each
    /// merge with one phi per register (as the lowering makes them), then a
    /// loop, and a tail that reads only the first `read` registers.
    fn synthetic(regs: usize, stages: usize, read: usize) -> Module {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        let f = m.function("dx.op.synthetic", fty, Some(Attr::ReadNone), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let mut b = m.new_block();
        let mut cur: Vec<V> = (0..regs).map(|r| m.i32(r as u32)).collect();
        for s in 0..stages {
            let c = m.cmp(b, pred::EQ, cur[0], cur[s % regs]);
            let (t, e, j) = (m.new_block(), m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(c, t, e));
            let x = m.call(t, f, vec![cur[s % regs], cur[(s + 1) % regs]]);
            m.terminate(t, Term::Br(j));
            m.terminate(e, Term::Br(j));
            cur = (0..regs)
                .map(|r| {
                    let p = m.phi(j, i32t);
                    let tv = if r == s % regs { x } else { cur[r] };
                    m.set_phi(p, vec![(tv, t), (cur[r], e)]);
                    p
                })
                .collect();
            b = j;
        }
        // A loop: header phis fed back from an empty latch (which is folded).
        let (head, body, latch, exit) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        let phis: Vec<V> = (0..regs).map(|_| m.phi(head, i32t)).collect();
        let one = m.i32(1);
        let stepped: Vec<V> = phis
            .iter()
            .map(|&p| m.bin(body, Bin::Add, p, one))
            .collect();
        let c = m.cmp(body, pred::IULT, stepped[0], cur[0]);
        m.terminate(head, Term::Br(body));
        m.terminate(body, Term::CondBr(c, latch, exit));
        m.terminate(latch, Term::Br(head));
        for r in 0..regs {
            m.set_phi(phis[r], vec![(cur[r], b), (stepped[r], latch)]);
        }
        let mut acc = stepped[0];
        for &v in &stepped[1..read.max(1)] {
            acc = m.bin(exit, Bin::Add, acc, v);
        }
        let _ = m.call(exit, f, vec![acc, cur[0]]);
        m.terminate(exit, Term::Ret);
        m
    }

    /// FNV-1a, to pin a written module's exact bytes.
    fn fnv(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    /// Liveness as `write` computed it before the worklist: whole passes over
    /// the instructions until one changes nothing.
    fn live_by_passes(m: &Module) -> Vec<bool> {
        let mut live = vec![false; m.insts.len()];
        for b in &m.blocks {
            for &i in &b.body {
                live[i as usize] = true;
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = b.term {
                live[c as usize] = true;
            }
        }
        let mut changed = true;
        while changed {
            changed = false;
            for (i, inst) in m.insts.iter().enumerate() {
                if live[i] {
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(j) = v
                            && !live[j as usize]
                        {
                            live[j as usize] = true;
                            changed = true;
                        }
                    });
                }
            }
        }
        live
    }

    #[test]
    fn worklist_liveness_matches_passes() {
        for (regs, stages, read) in [(1, 0, 1), (1, 1, 1), (4, 3, 1), (8, 17, 3), (16, 40, 16)] {
            let m = synthetic(regs, stages, read);
            let live = m.live(&m.blocks);
            assert_eq!(live, live_by_passes(&m), "{regs} regs x {stages} stages");
        }
    }

    #[test]
    fn unread_phis_are_dropped() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let (entry, join) = (m.new_block(), m.new_block());
        let (a, b) = (m.i32(1), m.i32(2));
        m.terminate(entry, Term::Br(join));
        let read = m.phi(join, i32t);
        let unread = m.phi(join, i32t);
        // A cycle of phis that only feed each other stays dead.
        let cyc_a = m.phi(join, i32t);
        let cyc_b = m.phi(join, i32t);
        m.set_phi(read, vec![(a, entry)]);
        m.set_phi(unread, vec![(b, entry)]);
        m.set_phi(cyc_a, vec![(cyc_b, entry)]);
        m.set_phi(cyc_b, vec![(cyc_a, entry)]);
        let sum = m.bin(join, Bin::Add, read, b);
        m.terminate(join, Term::Ret);
        let ids = |v: V| match v {
            V::Inst(i) => i as usize,
            _ => unreachable!(),
        };
        let live = m.live(&m.blocks);
        assert!(live[ids(read)] && live[ids(sum)]);
        assert!(!live[ids(unread)] && !live[ids(cyc_a)] && !live[ids(cyc_b)]);
        assert_eq!(live, live_by_passes(&m));
    }

    #[test]
    fn empty_latch_with_dead_phis_is_folded() {
        // Two identical loops except one has an unread phi in its empty latch;
        // both must fold the latch and emit identical bitcode.
        let build = |with_dead_phi: bool| {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(void, vec![i32t]);
            let f = m.function("sink", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let (entry, head, body, latch, exit) = (
                m.new_block(),
                m.new_block(),
                m.new_block(),
                m.new_block(),
                m.new_block(),
            );
            let (z, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
            m.terminate(entry, Term::Br(head));
            let i = m.phi(head, i32t);
            m.terminate(head, Term::Br(body));
            let next = m.bin(body, Bin::Add, i, one);
            let cond = m.cmp(body, pred::IULT, next, ten);
            m.terminate(body, Term::CondBr(cond, latch, exit));
            if with_dead_phi {
                let dead = m.phi(latch, i32t);
                m.set_phi(dead, vec![(next, body)]);
            }
            m.terminate(latch, Term::Br(head));
            m.set_phi(i, vec![(z, entry), (next, latch)]);
            let _ = m.call(exit, f, vec![next]);
            m.terminate(exit, Term::Ret);
            m.write()
        };
        assert_eq!(build(false), build(true));
    }

    /// A loop exit that returns gets a return block of its own: dxil-spirv
    /// would otherwise drop the return as the loop's merge block.
    #[test]
    fn a_loop_exit_that_returns_is_split() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(void, vec![i32t]);
        let f = m.function("sink", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head, body, latch, exit] = [(); 5].map(|()| m.new_block());
        let (z, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
        m.terminate(entry, Term::Br(head));
        let i = m.phi(head, i32t);
        m.terminate(head, Term::Br(body));
        let next = m.bin(body, Bin::Add, i, one);
        let cond = m.cmp(body, pred::IULT, next, ten);
        m.terminate(body, Term::CondBr(cond, latch, exit));
        m.terminate(latch, Term::Br(head));
        m.set_phi(i, vec![(z, entry), (next, latch)]);
        let _ = m.call(exit, f, vec![next]);
        m.terminate(exit, Term::Ret);

        let blocks = m.split_returns();

        let Some(Term::Br(ret)) = blocks[exit].term else {
            panic!("the loop exit still returns: {:?}", blocks[exit].term);
        };
        assert_eq!(ret, m.blocks.len(), "the return block is appended");
        assert!(matches!(blocks[ret].term, Some(Term::Ret)));
        assert!(blocks[ret].phis.is_empty() && blocks[ret].body.is_empty());
        let preds: Vec<usize> = (0..blocks.len())
            .filter(|&b| successors(blocks[b].term).contains(&ret))
            .collect();
        assert_eq!(preds, [exit], "only the old return block reaches it");
        // The split is per write: the module itself keeps its return.
        assert!(matches!(m.blocks[exit].term, Some(Term::Ret)));
        assert!(!m.write().is_empty());
    }

    /// Returns outside a loop are split too: a branch to a fresh return is
    /// valid everywhere, and no block that held a return may keep it.
    #[test]
    fn every_return_block_is_split() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, left, right] = [(); 3].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let cond = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(cond, left, right));
        m.terminate(left, Term::Ret);
        m.terminate(right, Term::Ret);

        let blocks = m.split_returns();

        assert_eq!(
            blocks.len(),
            m.blocks.len() + 2,
            "one return block per return"
        );
        for b in 0..m.blocks.len() {
            assert!(
                !matches!(blocks[b].term, Some(Term::Ret)),
                "block {b} still returns"
            );
        }
        for r in m.blocks.len()..blocks.len() {
            assert!(matches!(blocks[r].term, Some(Term::Ret)));
            let preds: Vec<usize> = (0..blocks.len())
                .filter(|&b| successors(blocks[b].term).contains(&r))
                .collect();
            assert_eq!(preds.len(), 1, "block {r} has {preds:?}");
        }
        assert!(!m.write().is_empty());
    }

    /// An empty return block three edges meet in gets one pure return per
    /// edge: the structuriser transposes one loop's exit and leaves the other
    /// loops' synthetic merge without a terminator.
    #[test]
    fn a_shared_empty_return_gets_one_return_per_predecessor() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, a, b, mid, shared] = [(); 5].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(c, a, b));
        m.terminate(a, Term::Br(shared));
        let d = m.cmp(b, pred::NE, one, two);
        // Two edges into the shared return from `b`: the direct arm and `mid`.
        m.terminate(b, Term::CondBr(d, mid, shared));
        m.terminate(mid, Term::Br(shared));
        m.terminate(shared, Term::Ret);

        let blocks = m.split_returns();

        let base = m.blocks.len();
        assert_eq!(blocks.len(), base + 3, "one return per incoming edge");
        // The fresh returns come in predecessor (block) order.
        let ret_a = match blocks[a].term {
            Some(Term::Br(t)) => t,
            other => panic!("a: {other:?}"),
        };
        let Some(Term::CondBr(_, keep, ret_b)) = blocks[b].term else {
            panic!("b: {:?}", blocks[b].term);
        };
        let ret_mid = match blocks[mid].term {
            Some(Term::Br(t)) => t,
            other => panic!("mid: {other:?}"),
        };
        assert_eq!(keep, mid, "b's other arm is untouched");
        assert_eq!((ret_a, ret_b, ret_mid), (base, base + 1, base + 2));
        for r in [ret_a, ret_b, ret_mid] {
            assert!(matches!(blocks[r].term, Some(Term::Ret)));
            assert!(blocks[r].body.is_empty() && blocks[r].phis.is_empty());
        }
        let preds_of = |target: usize| -> Vec<usize> {
            (0..blocks.len())
                .filter(|&q| successors(blocks[q].term).contains(&target))
                .collect()
        };
        // The old block keeps its return but nothing reaches it any more;
        // layout starts at the entry, so it is dropped whole.
        assert!(matches!(blocks[shared].term, Some(Term::Ret)));
        assert!(
            preds_of(shared).is_empty(),
            "the shared return still has {:?}",
            preds_of(shared)
        );
        let mut reached = vec![false; blocks.len()];
        let mut stack = vec![entry];
        reached[entry] = true;
        while let Some(q) = stack.pop() {
            for &s in successors(blocks[q].term).iter() {
                if !reached[s] {
                    reached[s] = true;
                    stack.push(s);
                }
            }
        }
        assert!(!reached[shared], "the former shared return is still reachable");
        // No returning block is a merge target for more than one edge.
        for (q, blk) in blocks.iter().enumerate() {
            if matches!(blk.term, Some(Term::Ret)) {
                assert!(
                    preds_of(q).len() <= 1,
                    "returning block {q} has {} predecessors",
                    preds_of(q).len()
                );
            }
        }
        for r in [ret_a, ret_b, ret_mid] {
            assert!(reached[r], "fresh return {r} is orphaned");
            assert_eq!(preds_of(r).len(), 1);
        }
        assert!(!m.write().is_empty());
    }

    /// A returning block that still holds instructions keeps the plain split:
    /// its body and phis must stay in the block that is written.
    #[test]
    fn a_return_block_with_body_keeps_the_plain_split() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![]);
        let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, a, b, shared] = [(); 4].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(c, a, b));
        m.terminate(a, Term::Br(shared));
        m.terminate(b, Term::Br(shared));
        let p = m.phi(shared, i32t);
        m.set_phi(p, vec![(one, a), (two, b)]);
        let _ = m.call(shared, sink, vec![]);
        m.terminate(shared, Term::Ret);

        let blocks = m.split_returns();

        let fresh = match blocks[shared].term {
            Some(Term::Br(t)) => t,
            other => panic!("shared: {other:?}"),
        };
        assert_eq!(fresh, m.blocks.len(), "one fresh return, not one per edge");
        assert!(matches!(blocks[fresh].term, Some(Term::Ret)));
        assert_eq!(blocks[shared].body.len(), 1, "the call stays");
        assert_eq!(blocks[shared].phis.len(), 1, "the phi stays");
        assert_eq!(&*successors(blocks[a].term), &[shared]);
        assert_eq!(&*successors(blocks[b].term), &[shared]);
        assert!(successors(blocks[fresh].term).is_empty());
        assert!(!m.write().is_empty());
    }

    /// A loop whose only exit is a bare return block keeps that exit, and the
    /// single return is split off its block; with one return the unify has
    /// nothing to merge.
    #[test]
    fn a_loop_that_exits_to_a_bare_return_keeps_its_exit() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head, body, latch, exit, ret] = [(); 6].map(|()| m.new_block());
        let (zero, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
        m.terminate(entry, Term::Br(head));
        let i = m.phi(head, i32t);
        m.terminate(head, Term::Br(body));
        let next = m.bin(body, Bin::Add, i, one);
        let cond = m.cmp(body, pred::IULT, next, ten);
        m.terminate(body, Term::CondBr(cond, latch, exit));
        m.terminate(latch, Term::Br(head));
        m.set_phi(i, vec![(zero, entry), (next, latch)]);
        m.terminate(exit, Term::Br(ret));
        m.terminate(ret, Term::Ret);

        let blocks = m.normalized_blocks();

        // The split appends one return; the unify counts one return and
        // leaves the blocks alone.
        let base = m.blocks.len();
        assert_eq!(blocks.len(), base + 1, "the split appends one return");
        let Some(Term::CondBr(_, again, leave)) = blocks[body].term else {
            panic!("body: {:?}", blocks[body].term);
        };
        assert_eq!(again, latch);
        assert_eq!(leave, exit, "the loop still exits to its own block");
        assert_eq!(
            &*successors(blocks[exit].term),
            &[ret],
            "the exit branches to the return"
        );
        assert_eq!(
            &*successors(blocks[ret].term),
            &[base],
            "the return is split into a bare return"
        );
        assert!(matches!(blocks[base].term, Some(Term::Ret)));
        assert!(blocks[base].body.is_empty() && blocks[base].phis.is_empty());
        for b in 0..base {
            assert!(
                !matches!(blocks[b].term, Some(Term::Ret)),
                "block {b} still returns"
            );
        }
        // The exit runs, and the block the function returns through is the
        // one the split appended.
        let mut reached = vec![false; blocks.len()];
        reached[entry] = true;
        let mut stack = vec![entry];
        while let Some(q) = stack.pop() {
            for &s in successors(blocks[q].term).iter() {
                if !reached[s] {
                    reached[s] = true;
                    stack.push(s);
                }
            }
        }
        assert!(reached[exit] && reached[ret] && reached[base]);
        assert!(!m.write().is_empty());
    }

    /// The same loop with real work at its exit keeps the work where it is:
    /// the split moves only the return into a bare block of its own.
    #[test]
    fn a_loop_exit_into_real_work_moves_only_its_return() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(void, vec![i32t]);
        let f = m.function("sink", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head, body, latch, exit] = [(); 5].map(|()| m.new_block());
        let (zero, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
        m.terminate(entry, Term::Br(head));
        let i = m.phi(head, i32t);
        m.terminate(head, Term::Br(body));
        let next = m.bin(body, Bin::Add, i, one);
        let cond = m.cmp(body, pred::IULT, next, ten);
        m.terminate(body, Term::CondBr(cond, latch, exit));
        m.terminate(latch, Term::Br(head));
        m.set_phi(i, vec![(zero, entry), (next, latch)]);
        let _ = m.call(exit, f, vec![next]);
        m.terminate(exit, Term::Ret);

        let blocks = m.normalized_blocks();

        let base = m.blocks.len();
        assert_eq!(blocks.len(), base + 1);
        let Some(Term::CondBr(_, again, leave)) = blocks[body].term else {
            panic!("body: {:?}", blocks[body].term);
        };
        assert_eq!(again, latch);
        assert_eq!(leave, exit, "the loop still exits to its own block");
        assert_eq!(blocks[exit].body.len(), 1, "the call stays");
        let fresh = match blocks[exit].term {
            Some(Term::Br(t)) => t,
            other => panic!("exit: {other:?}"),
        };
        assert_eq!(fresh, base);
        assert!(matches!(blocks[fresh].term, Some(Term::Ret)));
        assert!(!m.write().is_empty());
    }

    /// Two sibling loops each exiting to a bare return: the split gives each
    /// exit a return of its own, and the unify reconverges both on one block.
    #[test]
    fn two_loops_that_exit_to_returns_share_one_return() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head_a, body_a, latch_a, exit_a, ret_a, head_b, body_b, latch_b, exit_b, ret_b] =
            [(); 11].map(|()| m.new_block());
        let (zero, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
        let c = m.cmp(entry, pred::EQ, zero, one);
        m.terminate(entry, Term::CondBr(c, head_a, head_b));
        let i = m.phi(head_a, i32t);
        m.terminate(head_a, Term::Br(body_a));
        let next = m.bin(body_a, Bin::Add, i, one);
        let cond = m.cmp(body_a, pred::IULT, next, ten);
        m.terminate(body_a, Term::CondBr(cond, latch_a, exit_a));
        m.terminate(latch_a, Term::Br(head_a));
        m.set_phi(i, vec![(zero, entry), (next, latch_a)]);
        m.terminate(exit_a, Term::Br(ret_a));
        m.terminate(ret_a, Term::Ret);
        let j = m.phi(head_b, i32t);
        m.terminate(head_b, Term::Br(body_b));
        let next_b = m.bin(body_b, Bin::Add, j, one);
        let cond_b = m.cmp(body_b, pred::IULT, next_b, ten);
        m.terminate(body_b, Term::CondBr(cond_b, latch_b, exit_b));
        m.terminate(latch_b, Term::Br(head_b));
        m.set_phi(j, vec![(one, entry), (next_b, latch_b)]);
        m.terminate(exit_b, Term::Br(ret_b));
        m.terminate(ret_b, Term::Ret);

        let blocks = m.normalized_blocks();

        // The split gives each loop exit its own return block; the unify then
        // appends the shared return.
        let base = m.blocks.len();
        assert_eq!(
            blocks.len(),
            base + 3,
            "one return per loop exit, then one shared return"
        );
        for (body, exit) in [(body_a, exit_a), (body_b, exit_b)] {
            let Some(Term::CondBr(_, _, leave)) = blocks[body].term else {
                panic!("body: {:?}", blocks[body].term);
            };
            assert_eq!(leave, exit, "the loop still exits to its own block");
        }
        // Each exit still branches to the return the split gave it, and both
        // of those reach one shared return.
        let returns: Vec<usize> = (0..blocks.len())
            .filter(|&b| matches!(blocks[b].term, Some(Term::Ret)))
            .collect();
        assert_eq!(returns, [blocks.len() - 1], "one shared return, appended");
        for (_, exit) in [(body_a, exit_a), (body_b, exit_b)] {
            let Some(Term::Br(old)) = blocks[exit].term else {
                panic!("exit: {:?}", blocks[exit].term);
            };
            let Some(Term::Br(fresh)) = blocks[old].term else {
                panic!("old return {old}: {:?}", blocks[old].term);
            };
            assert_eq!(&*successors(blocks[fresh].term), &returns, "exit {exit}");
        }
        assert!(!m.write().is_empty());
    }

    /// A phi at the exit stays in the exit block: the split only adds the
    /// return block after it, and the unify has one return to work with.
    #[test]
    fn a_phi_at_the_exit_is_kept() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head, body, latch, exit, ret] = [(); 6].map(|()| m.new_block());
        let (zero, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
        m.terminate(entry, Term::Br(head));
        let i = m.phi(head, i32t);
        m.terminate(head, Term::Br(body));
        let next = m.bin(body, Bin::Add, i, one);
        let c = m.cmp(body, pred::IULT, next, ten);
        m.terminate(body, Term::CondBr(c, latch, exit));
        let d = m.cmp(latch, pred::IULT, next, ten);
        m.terminate(latch, Term::CondBr(d, head, exit));
        m.set_phi(i, vec![(zero, entry), (next, latch)]);
        let p = m.phi(exit, i32t);
        m.set_phi(p, vec![(next, body), (next, latch)]);
        m.terminate(exit, Term::Br(ret));
        m.terminate(ret, Term::Ret);

        let blocks = m.normalized_blocks();

        let base = m.blocks.len();
        assert_eq!(blocks.len(), base + 1);
        let Some(Term::CondBr(_, _, leave_body)) = blocks[body].term else {
            panic!("body: {:?}", blocks[body].term);
        };
        assert_eq!(leave_body, exit, "the exit edge still goes to the phi block");
        let Some(Term::CondBr(_, _, leave_latch)) = blocks[latch].term else {
            panic!("latch: {:?}", blocks[latch].term);
        };
        assert_eq!(leave_latch, exit);
        assert_eq!(blocks[exit].phis.len(), 1, "the phi stays");
        assert!(blocks[exit].body.is_empty());
        assert_eq!(&*successors(blocks[exit].term), &[ret]);
        // Both loop edges reached the exit, so it and its return stay live.
        let mut reached = vec![false; blocks.len()];
        reached[entry] = true;
        let mut stack = vec![entry];
        while let Some(q) = stack.pop() {
            for &s in successors(blocks[q].term).iter() {
                if !reached[s] {
                    reached[s] = true;
                    stack.push(s);
                }
            }
        }
        assert!(reached[exit] && reached[ret]);
        assert!(!m.write().is_empty());
    }

    /// The measured crash shape: a bare return block shared by the loop's
    /// latch and a block outside the loop. The split gives each predecessor a
    /// return of its own and the unify reconverges them on one block.
    #[test]
    fn a_shared_return_outside_the_loop_is_split_per_edge() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head, body, latch, outside, shared] = [(); 6].map(|()| m.new_block());
        let (zero, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
        let c = m.cmp(entry, pred::EQ, zero, one);
        m.terminate(entry, Term::CondBr(c, head, outside));
        let i = m.phi(head, i32t);
        m.terminate(head, Term::Br(body));
        let next = m.bin(body, Bin::Add, i, one);
        m.terminate(body, Term::Br(latch));
        let keep = m.cmp(latch, pred::IULT, next, ten);
        m.terminate(latch, Term::CondBr(keep, head, shared));
        m.set_phi(i, vec![(zero, entry), (next, latch)]);
        m.terminate(outside, Term::Br(shared));
        m.terminate(shared, Term::Ret);

        let split = m.split_returns();
        let blocks = m.normalized_blocks();

        // The split gives each predecessor of `shared` a bare return of its
        // own; the unify then makes one return for the whole function.
        let latch_ret = match split[latch].term {
            Some(Term::CondBr(_, keep_head, own)) => {
                assert_eq!(keep_head, head);
                own
            }
            other => panic!("latch: {other:?}"),
        };
        let outside_ret = match split[outside].term {
            Some(Term::Br(t)) => t,
            other => panic!("outside: {other:?}"),
        };
        assert_ne!(latch_ret, outside_ret, "one return per predecessor");
        assert!(matches!(split[latch_ret].term, Some(Term::Ret)));
        assert!(matches!(split[outside_ret].term, Some(Term::Ret)));

        let ret = split.len();
        assert_eq!(blocks.len(), ret + 1, "the unify appends one return");
        for b in 0..ret {
            assert!(
                !matches!(blocks[b].term, Some(Term::Ret)),
                "block {b} still returns"
            );
        }
        assert!(matches!(blocks[ret].term, Some(Term::Ret)));
        assert!(blocks[ret].body.is_empty() && blocks[ret].phis.is_empty());
        let Some(Term::CondBr(_, keep_head, leave)) = blocks[latch].term else {
            panic!("latch: {:?}", blocks[latch].term);
        };
        assert_eq!(keep_head, head);
        assert_eq!(leave, latch_ret, "the latch exits to its own return");
        assert_eq!(
            &*successors(blocks[latch_ret].term),
            &[ret],
            "both returns merge"
        );
        assert_eq!(&*successors(blocks[outside_ret].term), &[ret]);
        assert!(!m.write().is_empty());
    }

    /// Several returns on different paths become branches to one new return
    /// block: dxil-spirv promotes a breaking selection into a fake loop whose
    /// merge resolves to EXIT, a node it never emits.
    #[test]
    fn returns_reconverge_on_one_block() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, left, right, x, y] = [(); 5].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(c, left, right));
        let d = m.cmp(left, pred::NE, one, two);
        m.terminate(left, Term::CondBr(d, x, y));
        m.terminate(x, Term::Ret);
        m.terminate(y, Term::Ret);
        m.terminate(right, Term::Ret);

        let blocks = Module::unify_returns(&m.blocks);

        let r = m.blocks.len();
        assert_eq!(blocks.len(), r + 1, "one block is appended");
        assert!(matches!(blocks[r].term, Some(Term::Ret)));
        assert!(blocks[r].body.is_empty() && blocks[r].phis.is_empty());
        for b in 0..r {
            assert!(
                !matches!(blocks[b].term, Some(Term::Ret)),
                "block {b} still returns"
            );
        }
        for old in [x, y, right] {
            assert_eq!(&*successors(blocks[old].term), &[r], "block {old}");
        }
        assert_eq!(&*successors(blocks[entry].term), &[left, right]);
    }

    /// A single return block is the shape dxil-spirv already handles, so the
    /// unify leaves every terminator exactly as it was.
    #[test]
    fn one_return_is_left_alone() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, left, right, shared] = [(); 4].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(c, left, right));
        m.terminate(left, Term::Br(shared));
        m.terminate(right, Term::Br(shared));
        m.terminate(shared, Term::Ret);

        let blocks = Module::unify_returns(&m.blocks);

        assert_eq!(blocks.len(), m.blocks.len(), "no block is appended");
        assert!(matches!(blocks[shared].term, Some(Term::Ret)));
        assert!(matches!(blocks[left].term, Some(Term::Br(t)) if t == shared));
        assert!(matches!(blocks[right].term, Some(Term::Br(t)) if t == shared));
        assert!(
            matches!(blocks[entry].term, Some(Term::CondBr(_, t, f)) if t == left && f == right)
        );
    }

    /// The blocks `write` serialises for a two-return function hold exactly
    /// one return-terminated block: the shared one the unify appends last.
    #[test]
    fn written_blocks_have_one_return() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, left, right] = [(); 3].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(c, left, right));
        m.terminate(left, Term::Ret);
        m.terminate(right, Term::Ret);

        // The split gives each return its own block; the unify then merges
        // both into one appended block.
        let split = m.split_returns();
        let fresh: Vec<usize> = [left, right]
            .iter()
            .map(|&b| match split[b].term {
                Some(Term::Br(t)) => t,
                other => panic!("block {b}: {other:?}"),
            })
            .collect();
        let blocks = m.normalized_blocks();

        let returns: Vec<usize> = (0..blocks.len())
            .filter(|&b| matches!(blocks[b].term, Some(Term::Ret)))
            .collect();
        assert_eq!(returns, [blocks.len() - 1], "one return, appended last");
        for &f in &fresh {
            assert_eq!(&*successors(blocks[f].term), &returns, "block {f}");
        }
        assert!(!m.write().is_empty());
    }

    /// The measured crash shape: a DAG whose two selection joins return on
    /// separate paths. dxil-spirv promotes one of the selections into a fake
    /// loop whose merge is EXIT; after the unify every return reaches one
    /// block that is emitted.
    #[test]
    fn a_dag_with_two_joins_gets_one_return() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, left, right, l1, l2, r1, r2] = [(); 7].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::EQ, one, two);
        m.terminate(entry, Term::CondBr(c, left, right));
        let d = m.cmp(left, pred::NE, one, two);
        m.terminate(left, Term::CondBr(d, l1, l2));
        let e = m.cmp(right, pred::ULT, one, two);
        m.terminate(right, Term::CondBr(e, r1, r2));
        for j in [l1, l2, r1, r2] {
            m.terminate(j, Term::Ret);
        }

        let split = m.split_returns();
        let returns_in_split = split
            .iter()
            .filter(|b| matches!(b.term, Some(Term::Ret)))
            .count();
        assert_eq!(returns_in_split, 4, "the split returns one block per ret");

        let blocks = m.normalized_blocks();

        let returns: Vec<usize> = (0..blocks.len())
            .filter(|&b| matches!(blocks[b].term, Some(Term::Ret)))
            .collect();
        assert_eq!(returns, [blocks.len() - 1], "one shared return, appended");
        assert_eq!(&*successors(blocks[entry].term), &[left, right]);
        for j in [l1, l2, r1, r2] {
            let Some(Term::Br(t)) = blocks[j].term else {
                panic!("block {j}: {:?}", blocks[j].term);
            };
            assert_eq!(&*successors(blocks[t].term), &returns, "block {j}");
        }
        assert!(!m.write().is_empty());
    }

    /// A loop header with two back edges gets one, through a new block that
    /// joins the values consumed after the loop.
    #[test]
    fn a_header_with_two_back_edges_joins_phi_inputs() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![i32t]);
        let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, head, body, mid, exit] = [(); 5].map(|()| m.new_block());
        let (zero, one, two) = (m.i32(0), m.i32(1), m.i32(2));
        m.terminate(entry, Term::Br(head));
        let p = m.phi(head, i32t);
        m.terminate(head, Term::Br(body));
        let x = m.bin(body, Bin::Add, p, one);
        let c = m.cmp(body, pred::IULT, x, two);
        m.terminate(body, Term::CondBr(c, head, mid));
        let y = m.bin(mid, Bin::Add, x, one);
        let d = m.cmp(mid, pred::IULT, y, two);
        m.terminate(mid, Term::CondBr(d, head, exit));
        let _ = m.call(exit, sink, vec![p]);
        m.terminate(exit, Term::Ret);
        m.set_phi(p, vec![(zero, entry), (x, body), (y, mid)]);

        m.single_latches();

        let latch = m.blocks.len() - 1;
        assert_eq!(&*m.successors(body), &[latch, mid]);
        assert_eq!(&*m.successors(mid), &[latch, exit]);
        assert_eq!(&*m.successors(latch), &[head]);
        let incoming = match p {
            V::Inst(id) => match &m.insts[id as usize].op {
                Op::Phi(incoming) => incoming.clone(),
                op => panic!("{op:?}"),
            },
            value => panic!("{value:?}"),
        };
        assert_eq!(incoming[0], (zero, entry));
        assert_eq!(incoming[1].1, latch);
        let joined = match incoming[1].0 {
            V::Inst(id) => match &m.insts[id as usize].op {
                Op::Phi(incoming) => incoming.clone(),
                op => panic!("{op:?}"),
            },
            value => panic!("{value:?}"),
        };
        assert_eq!(joined, [(x, body), (y, mid)]);
        assert!(!m.write().is_empty());
    }

    /// An inner loop's latch that leaves straight to the outer loop's header
    /// gets a dedicated outer edge while its consumed phis keep their sources.
    #[test]
    fn a_block_branching_back_to_two_headers_keeps_phi_consumers() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![i32t]);
        let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, outer, inner, body, exit] = [(); 5].map(|()| m.new_block());
        let (zero, one, two) = (m.i32(0), m.i32(1), m.i32(2));
        m.terminate(entry, Term::Br(outer));
        let o = m.phi(outer, i32t);
        let c = m.cmp(outer, pred::IULT, o, two);
        m.terminate(outer, Term::CondBr(c, inner, exit));
        let i = m.phi(inner, i32t);
        m.terminate(inner, Term::Br(body));
        let x = m.bin(body, Bin::Add, i, one);
        let d = m.cmp(body, pred::IULT, x, two);
        m.terminate(body, Term::CondBr(d, inner, outer));
        let _ = m.call(exit, sink, vec![o]);
        m.terminate(exit, Term::Ret);
        m.set_phi(o, vec![(zero, entry), (x, body)]);
        m.set_phi(i, vec![(o, outer), (x, body)]);

        m.single_latches();

        let latch = m.blocks.len() - 1;
        assert_eq!(&*m.successors(body), &[inner, latch]);
        assert_eq!(&*m.successors(latch), &[outer]);
        let incoming = |v: V| match v {
            V::Inst(id) => match &m.insts[id as usize].op {
                Op::Phi(incoming) => incoming.clone(),
                op => panic!("{op:?}"),
            },
            value => panic!("{value:?}"),
        };
        assert_eq!(incoming(o), [(zero, entry), (x, latch)]);
        assert_eq!(incoming(i), [(o, outer), (x, body)]);
        assert!(!m.write().is_empty());
    }

    /// Folding two empty latches would recreate two back edges from one block.
    #[test]
    fn empty_latches_to_two_headers_fold_once() {
        // `latches`: the inner and outer back edges each use an empty block;
        // otherwise only the inner one does, and the outer one is direct.
        let build = |latches: bool| {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let source_ty = m.func_ty(i32t, vec![i32t]);
            let source = m.function("source", source_ty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let [entry, outer, inner, body, exit] = [(); 5].map(|()| m.new_block());
            let two = m.i32(2);
            let x = m.call(entry, source, vec![two]);
            m.terminate(entry, Term::Br(outer));
            let c = m.cmp(outer, pred::IULT, x, two);
            m.terminate(outer, Term::CondBr(c, inner, exit));
            m.terminate(inner, Term::Br(body));
            let d = m.cmp(body, pred::IULT, x, two);
            let to_inner = m.new_block();
            m.terminate(to_inner, Term::Br(inner));
            let to_outer = if latches {
                let latch = m.new_block();
                m.terminate(latch, Term::Br(outer));
                latch
            } else {
                outer
            };
            m.terminate(body, Term::CondBr(d, to_inner, to_outer));
            m.terminate(exit, Term::Ret);
            m.write()
        };

        assert_eq!(build(true), build(false));
    }

    /// `entry` branches to two empty edge blocks, each jumping to its own
    /// join; both edges can be left out. Returns the blocks and the values
    /// the phis must name after the pass.
    fn empty_edges() -> (Module, usize, usize, V, V, V) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let sink_ty = m.func_ty(void, vec![i32t]);
        let sink = m.function("sink", sink_ty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let [entry, a, b, join, join2] = [(); 5].map(|()| m.new_block());
        let (one, two) = (m.i32(1), m.i32(2));
        let c = m.cmp(entry, pred::IULT, one, two);
        m.terminate(entry, Term::CondBr(c, a, b));
        m.terminate(a, Term::Br(join));
        m.terminate(b, Term::Br(join2));
        let p = m.phi(join, i32t);
        let x = m.bin(join, Bin::Add, p, one);
        let _ = m.call(join, sink, vec![x]);
        m.terminate(join, Term::Br(join2));
        let q = m.phi(join2, i32t);
        let y = m.bin(join2, Bin::Add, q, two);
        let _ = m.call(join2, sink, vec![y]);
        m.terminate(join2, Term::Ret);
        m.set_phi(p, vec![(one, a)]);
        m.set_phi(q, vec![(x, join), (two, b)]);
        (m, entry, join2, one, two, x)
    }

    /// The blocks reached from the entry: what `write` lays out.
    fn reachable(m: &Module) -> usize {
        let mut seen = vec![false; m.blocks.len()];
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in m.successors(b).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen.iter().filter(|&&s| s).count()
    }

    fn phi_input(m: &Module, block: usize) -> Vec<(V, usize)> {
        let id = m.blocks[block].phis[0];
        match &m.insts[id as usize].op {
            Op::Phi(incoming) => incoming.clone(),
            op => panic!("{op:?}"),
        }
    }

    #[test]
    fn an_empty_edge_block_is_left_out_and_phis_name_the_block_before() {
        let (mut m, entry, join2, one, two, x) = empty_edges();
        let bodies: Vec<Vec<u32>> = m.blocks.iter().map(|b| b.body.clone()).collect();
        let insts = m.insts.len();
        assert_eq!(reachable(&m), 5);
        m.skip_empty_edges();
        // Both edges collapse onto the entry; no instruction is made, dropped or reordered.
        assert_eq!(&*m.successors(entry), &[3, join2]);
        assert_eq!(reachable(&m), 3, "the empty edges are left out of the layout");
        assert!(m.blocks[1].term.is_none() && m.blocks[2].term.is_none());
        assert_eq!(m.insts.len(), insts, "no instruction is made or dropped");
        for b in [0, 3, 4] {
            assert_eq!(m.blocks[b].body, bodies[b], "block {b}'s instructions stay in order");
        }
        assert_eq!(phi_input(&m, 3), [(one, entry)], "the first join names the entry");
        assert_eq!(phi_input(&m, 4), [(x, 3), (two, entry)], "the second join too");
        assert!(!m.write().is_empty());
    }

    #[test]
    fn the_join_edges_switch_gates_the_pass() {
        assert!(!super::super::join_edges_for(None), "unset is off");
        assert!(super::super::join_edges_for(Some(std::ffi::OsStr::new("1"))));
        assert!(!super::super::join_edges_for(Some(std::ffi::OsStr::new("0"))));
        assert!(
            !super::super::join_edges_for(Some(std::ffi::OsStr::new("on"))),
            "only `1` asks for it"
        );

        let (mut m, ..) = empty_edges();
        super::super::TEST_JOIN_EDGES.with(|c| c.set(Some(false)));
        m.maybe_skip_empty_edges();
        assert_eq!(reachable(&m), 5, "off leaves every empty edge block");
        let (mut m, ..) = empty_edges();
        super::super::TEST_JOIN_EDGES.with(|c| c.set(Some(true)));
        m.maybe_skip_empty_edges();
        assert_eq!(reachable(&m), 3, "on leaves them out");
        super::super::TEST_JOIN_EDGES.with(|c| c.set(None));
    }

    #[test]
    fn successors_of_each_terminator() {
        assert!(successors(None).is_empty());
        assert!(successors(Some(Term::Ret)).is_empty());
        assert_eq!(&*successors(Some(Term::Br(7))), &[7]);
        assert_eq!(&*successors(Some(Term::CondBr(V::Const(0), 3, 5))), &[3, 5]);
    }

    /// The written bytes are pinned to what the writer produced before the
    /// worklist and the reused record buffers. They moved once for the return
    /// split (a branch and a return record per returning block), not since.
    #[test]
    fn written_bytes_unchanged() {
        for ((regs, stages, read), len, hash) in [
            ((64, 64, 64), 38_920, 0x1070_8655_fc5d_cdb8),
            ((128, 256, 32), 295_956, 0x1ba4_b33a_f9ec_1364),
        ] {
            let bytes = synthetic(regs, stages, read).write();
            assert_eq!((bytes.len(), fnv(&bytes)), (len, hash), "{regs}x{stages}");
        }
    }

    /// A floating-point `Bin` with fast-math flags writes them as the
    /// record's fourth operand (`LVINUX_FAST_MATH`); without flags (the
    /// default) the record keeps three. An integer result writes none.
    #[test]
    fn a_float_binary_writes_its_fast_math_flags() {
        let build = |flags: u8, float: bool| {
            let mut m = Module::default();
            let void = m.void();
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            let (x, y) = if float {
                (m.f32(1.0f32.to_bits()), m.f32(2.0f32.to_bits()))
            } else {
                (m.i32(1), m.i32(2))
            };
            m.bin_flags(b, Bin::Mul, x, y, flags);
            m.terminate(b, Term::Ret);
            let _ = take_written_records();
            let bytes = m.write();
            (bytes, take_written_records().1)
        };
        let (plain, none) = build(0, true);
        assert_eq!(none, vec![(Bin::Mul as u64, 0, 3)], "no flags, no fourth operand");
        let (flagged, written) = build(0x18, true);
        assert_eq!(written, vec![(Bin::Mul as u64, 0x18, 4)]);
        assert_ne!(plain, flagged, "the flags word is in the written module");
        let (int_flagged, written) = build(0x18, false);
        let (int_plain, _) = build(0, false);
        assert_eq!(
            written,
            vec![(Bin::Mul as u64, 0, 3)],
            "an integer product has no fast-math flags"
        );
        assert_eq!(int_flagged, int_plain, "and is written as without them");
    }

    /// A module with a float multiply writes exactly the bytes the writer
    /// wrote before fast-math flags existed: the pair below was captured by
    /// running this test against that writer. With the flags at 0 the record
    /// is the old three-operand one, so the default translation is unchanged.
    #[test]
    fn a_float_binary_module_is_written_as_before() {
        let mut m = Module::default();
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (x, y) = (m.f32(1.0f32.to_bits()), m.f32(2.0f32.to_bits()));
        m.bin(b, Bin::Mul, x, y);
        m.terminate(b, Term::Ret);
        let bytes = m.write();
        assert_eq!(
            (bytes.len(), fnv(&bytes)),
            (620usize, 0x6d10_4f16_b9bf_d038),
            "the old writer's bytes"
        );
    }

    /// [`Module::f32_denorm`] adds attribute group 5, `fp32-denorm-mode` with
    /// the mode as a string attribute; none writes the four groups as before.
    #[test]
    fn the_entry_declares_the_f32_denormal_mode() {
        let build = |mode: Option<&'static str>| {
            let mut m = Module::default();
            let void = m.void();
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let b = m.new_block();
            m.terminate(b, Term::Ret);
            m.f32_denorm = mode;
            let _ = take_written_records();
            let bytes = m.write();
            (bytes, take_written_records().0)
        };
        let want = |mode: &str| {
            let mut r = vec![5, 0xFFFF_FFFF, 4];
            r.extend(chars("fp32-denorm-mode"));
            r.push(0);
            r.extend(chars(mode));
            r.push(0);
            r
        };
        let (plain, groups) = build(None);
        assert_eq!(groups.len(), 4, "no denormal mode, the four groups as before");
        let (ftz, groups) = build(Some("ftz"));
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[4], want("ftz"));
        assert_ne!(plain, ftz, "the attribute is in the written module");
        let (preserve, groups) = build(Some("preserve"));
        assert_eq!(groups[4], want("preserve"));
        assert_ne!(ftz, preserve);
    }

    #[test]
    #[ignore = "benchmark: cargo test --release -p lvinux-shader bitcode -- --ignored --nocapture"]
    fn bench_write() {
        for (regs, stages, read) in [(64, 64, 64), (128, 256, 32), (256, 512, 256)] {
            let m = synthetic(regs, stages, read);
            let bytes = m.write();
            let runs = 5;
            let t = std::time::Instant::now();
            for _ in 0..runs {
                std::hint::black_box(m.write());
            }
            let per = t.elapsed() / runs;
            println!(
                "write {regs} regs x {stages} stages ({} insts): {per:?}, {} bytes, fnv {:#018x}",
                m.insts.len(),
                bytes.len(),
                fnv(&bytes)
            );
        }
    }
}
