use super::*;
use crate::emit::by_hash::raw_sites::*;
use larp_shader_abi::emit::rr::reflection_noise_slot;
use larp_shader_abi::emit::sites::sun_shadows_abi::{RR_ON, USER_SUN_RR, USER_SUN_SEED};

use crate::emit::sites::sun_shadows::{WordOp, Words};

struct RayWords<'l, 'a>(&'l mut Lower<'a>);

impl Words for RayWords<'_, '_> {
    type W = V;

    fn word(&mut self, value: u32) -> V {
        self.0.s.m.i32(value)
    }

    fn op(&mut self, op: WordOp, a: V, b: V) -> V {
        let op = match op {
            WordOp::Add => Bin::Add,
            WordOp::Mul => Bin::Mul,
            WordOp::Shl => Bin::Shl,
            WordOp::LShr => Bin::LShr,
            WordOp::Or => Bin::Or,
            WordOp::Xor => Bin::Xor,
            WordOp::And => Bin::And,
        };
        self.0.s.m.bin(self.0.cur, op, a, b)
    }
}

fn ray_noise<T: Words>(words: &mut T, x: T::W, y: T::W, frame: T::W, render: T::W) -> [T::W; 2] {
    use WordOp::*;
    let frame = words.with(Shl, frame, 16);
    let z = words.op(Xor, render, frame);
    let mut v = [x, y, z].map(|axis| {
        let axis = words.with(Mul, axis, 1_664_525);
        words.with(Add, axis, 1_013_904_223)
    });
    for round in 0..2 {
        for (i, j, k) in [(0, 1, 2), (1, 2, 0), (2, 0, 1)] {
            let product = words.op(Mul, v[j], v[k]);
            v[i] = words.op(Add, v[i], product);
        }
        if round == 0 {
            v = v.map(|axis| {
                let high = words.with(LShr, axis, 16);
                words.op(Xor, axis, high)
            });
        }
    }
    [v[0], v[1]].map(|axis| words.with(LShr, axis, 8))
}

const DRAW_FRAMES_LOG: u32 = 3;
const DRAW_STEPS: [u32; 2] = [0xc13f_a9a9, 0x91e1_0da5];

fn draw_shift<T: Words>(words: &mut T, seed: T::W) -> T::W {
    let cycle = words.with(WordOp::LShr, seed, DRAW_FRAMES_LOG);
    let [x, y] = DRAW_STEPS.map(|step| {
        let place = words.with(WordOp::Mul, cycle, step);
        words.with(WordOp::LShr, place, 25)
    });
    let y = words.with(WordOp::Shl, y, 7);
    words.op(WordOp::Or, y, x)
}

fn moved_draw<T: Words>(words: &mut T, draw: T::W, shift: T::W) -> T::W {
    let [x, y] = [0x7f, 0x3f80].map(|texels| {
        let own = words.with(WordOp::And, draw, texels);
        let step = words.with(WordOp::And, shift, texels);
        let sum = words.op(WordOp::Add, own, step);
        words.with(WordOp::And, sum, texels)
    });
    let leaf = words.with(WordOp::And, draw, !0x3fff);
    let texel = words.op(WordOp::Or, x, y);
    words.op(WordOp::Or, texel, leaf)
}

fn walked_place<T: Words>(words: &mut T, own: T::W, frame: T::W) -> T::W {
    let step = words.with(WordOp::And, frame, Walk::ROUND - 1);
    let place = words.op(WordOp::Add, own, step);
    words.with(WordOp::And, place, Walk::PLACES - 1)
}

#[derive(Default, Debug, Eq, PartialEq)]
pub(super) struct Sites {
    hash: u64,
    seen: u8,
    keep: u16,
}

impl Sites {
    pub(super) fn current() -> Self {
        let hash = crate::emit::by_hash::current_hash();
        if let Some(raw) = scoped_rr_raw(hash) {
            Self {
                hash,
                seen: 0,
                keep: raw.keep,
            }
        } else {
            Self::default()
        }
    }

    #[inline]
    fn applies(&self, _inst: &Inst) -> bool {
        #[cfg(test)]
        if RESTORE.get().contains(&_inst.machine.offset) {
            return false;
        }
        self.hash != 0
    }

    fn hashed(&self) -> bool {
        self.keep == RrRaw::HASHED.keep
    }

    fn walks(&self) -> bool {
        self.hash != CULL && !self.hashed() && self.keep & WALKS != 0
    }

    fn means(&self) -> bool {
        self.hash != CULL && !self.hashed() && self.keep & MEANS != 0
    }

    fn mixes(&self) -> bool {
        self.hash != CULL && !self.hashed() && self.keep & MIXES != 0
    }

    fn settles(&self) -> bool {
        self.hash != CULL && !self.hashed() && self.keep & SETTLES != 0
    }

    pub(super) fn verify(&self) -> Result<(), Stop> {
        #[cfg(test)]
        if !RESTORE.get().is_empty() && self.seen == 0 {
            return Ok(());
        }
        let expected = match self.hash {
            MATERIAL => 0xff,
            OPAQUE if !self.hashed() => 7,
            OPAQUE | OPAQUE_SSR | ALPHA | WATER | WATER_SSR | CULL => 3,
            PROBE_PLACES | EXTRA_PROBE_PLACES => 7,
            LIGHT_IN_TIME => (if self.mixes() { 7 } else { 0 }) | (if self.settles() { 0x18 } else { 0 }),
            hash if repeated_draw(hash).is_some() => {
                let drawn = if self.walks() { 2 } else { 0 };
                let meant = match hash {
                    _ if !self.means() => 0,
                    CONES => 4,
                    _ => 0xc,
                };
                drawn | meant | u8::from(self.mixes())
            }
            _ => 0,
        };
        if self.seen != expected {
            return Err(unsupported(0, "missing raw reflection instruction"));
        }
        Ok(())
    }
}

impl Lower<'_> {
    fn raw_value(&self, at: usize, reg: Reg) -> Result<Value, Why> {
        self.x
            .p
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.machine.offset == at)
            .and_then(|i| i.read(reg))
            .ok_or("raw reflection operand")
    }

    fn raw_read(&mut self, at: usize, reg: Reg) -> Result<V, Why> {
        let value = self.raw_value(at, reg)?;
        self.i32_of(value)
    }

    fn raw_entering(&mut self, at: usize, reg: Reg) -> Result<V, Why> {
        let value = self.raw_value(at, reg)?;
        let (b, phi) = self
            .x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| Some((b, block.phis.iter().find(|phi| phi.value == value)?)))
            .ok_or("raw reflection loop")?;
        let entry = self.x.p.blocks[b]
            .preds
            .iter()
            .position(|&before| self.rpo[before] < self.rpo[b])
            .ok_or("raw reflection loop entry")?;
        self.i32_of(phi.args[entry])
    }

    fn raw_put(&mut self, value: Value, x: V) {
        let bits = self.as_int(x);
        self.vals.insert(value, Val::I32(bits));
        self.floats.insert(value, x);
    }

    fn raw_put_bits(&mut self, value: Value, bits: V) {
        self.vals.insert(value, Val::I32(bits));
        self.floats.remove(&value);
        self.lane_bits.remove(&value);
    }

    fn raw_repeat(
        &mut self,
        b: usize,
        span: std::ops::Range<usize>,
        seeds: &[(Value, V)],
        results: &[Value],
    ) -> Result<Vec<V>, Stop> {
        let insts = &self.x.p.blocks[b].insts;
        let mut made: Vec<Value> = seeds.iter().map(|seed| seed.0).collect();
        let mut again = Vec::new();
        for j in span {
            if insts[j].reads.iter().any(|read| made.contains(&read.1)) {
                made.extend(insts[j].writes.iter().map(|write| write.1));
                again.push(j);
            }
        }
        let (inst, site) = (self.cur_inst, self.cur_site);
        self.close_span();
        let held: Vec<_> = made
            .iter()
            .map(|value| {
                let float = self.floats.get(value).copied();
                let bit = self.lane_bits.get(value).copied();
                (*value, self.vals.unasked(value), float, bit)
            })
            .collect();
        self.bools.clear();
        for &(value, x) in seeds {
            self.vals.insert(value, Val::I32(x));
            self.floats.remove(&value);
        }
        for j in again {
            self.inst(b, j)?;
        }
        self.close_span();
        let results = results
            .iter()
            .map(|&value| self.float_of(value))
            .collect::<Result<Vec<V>, Why>>()
            .map_err(|why| unsupported(insts[inst].machine.offset, why))?;
        for (value, val, float, bit) in held {
            match val {
                Some(val) => self.vals.insert(value, val),
                None => self.vals.remove(&value),
            };
            match float {
                Some(float) => self.floats.insert(value, float),
                None => self.floats.remove(&value),
            };
            match bit {
                Some(bit) => self.lane_bits.insert(value, bit),
                None => self.lane_bits.remove(&value),
            };
        }
        self.bools.clear();
        (self.cur_inst, self.cur_site) = (inst, site);
        Ok(results)
    }

    pub(super) fn raw_before(&mut self, b: usize, i: usize) -> Result<(), Stop> {
        let inst = &self.x.p.blocks[b].insts[i];
        if !self.raw.applies(inst) {
            return Ok(());
        }
        let at = inst.machine.offset;
        if self.raw.walks()
            && let Some(walk) = walk(self.raw.hash)
        {
            return self.raw_walk(at, walk).map_err(|why| unsupported(at, why));
        }
        if !self.raw.means() {
            return Ok(());
        }
        if let Some(cones) = cones(self.raw.hash).filter(|cones| cones.done == at) {
            (self.cur_inst, self.cur_site) = (i, (b, i));
            return self.raw_cones(b, i, cones);
        }
        if let Some(gather) = gather(self.raw.hash)
            && let Some(gloss) = gather.gloss.iter().position(|gloss| gloss.store == at)
        {
            (self.cur_inst, self.cur_site) = (i, (b, i));
            return self.raw_gloss(b, i, &gather, gloss);
        }
        Ok(())
    }

    fn raw_cones(&mut self, b: usize, i: usize, cones: Cones) -> Result<(), Stop> {
        let why = |why| unsupported(cones.done, why);
        let insts = &self.x.p.blocks[b].insts;
        let find = |at: usize| {
            insts[..i]
                .iter()
                .position(|inst| inst.machine.offset == at)
                .ok_or_else(|| why("raw reflection cones"))
        };
        let made = |(at, reg): (usize, u8)| {
            insts[find(at)?]
                .write(Reg::V(reg))
                .ok_or_else(|| why("raw reflection cone value"))
        };
        let sums = [made(cones.sums[0])?, made(cones.sums[1])?, made(cones.sums[2])?, made(cones.sums[3])?];
        let draws = [made(cones.draws[0])?, made(cones.draws[1])?];
        let first = find(cones.draws[0].0)?.min(find(cones.draws[1].0)?);
        let mut own = Vec::new();
        for sum in sums {
            own.push(self.float_of(sum).map_err(why)?);
        }
        let mut total = own.clone();
        for turn in Cones::TURNS {
            let mut seeds = Vec::new();
            for (draw, part) in draws.into_iter().zip(turn) {
                let drawn = self.float_of(draw).map_err(why)?;
                let part = self.s.m.f32(part.to_bits());
                let moved = self.s.m.bin(self.cur, Bin::Add, drawn, part);
                seeds.push((draw, self.as_int(moved)));
            }
            let again = self.raw_repeat(b, first..i, &seeds, &sums)?;
            for (total, again) in total.iter_mut().zip(again) {
                *total = self.s.m.bin(self.cur, Bin::Add, *total, again);
            }
        }
        let live = self.guard(b, i).map_err(why)?;
        let share = self.s.m.f32((1.0 / (Cones::TURNS.len() + 1) as f32).to_bits());
        for ((sum, total), own) in sums.into_iter().zip(total).zip(own) {
            let mean = self.s.m.bin(self.cur, Bin::Mul, total, share);
            let mean = live.map_or(mean, |live| self.s.m.select(self.cur, live, mean, own));
            self.raw_put(sum, mean);
        }
        for at in cones.after {
            self.inst(b, find(at)?)?;
        }
        (self.cur_inst, self.cur_site) = (i, (b, i));
        self.raw.seen |= 4;
        Ok(())
    }

    fn raw_gloss(&mut self, b: usize, i: usize, gather: &Gather, gloss: usize) -> Result<(), Stop> {
        let Gloss { first, probe, light, store } = gather.gloss[gloss];
        let why = |why| unsupported(store, why);
        let insts = &self.x.p.blocks[b].insts;
        let first = insts[..i]
            .iter()
            .position(|inst| inst.machine.offset == first)
            .ok_or_else(|| why("raw reflection gloss"))?;
        let probe = insts[first]
            .read(Reg::V(probe))
            .ok_or_else(|| why("raw reflection gloss probe"))?;
        let light = light
            .iter()
            .map(|&reg| insts[i].read(Reg::V(reg)))
            .collect::<Option<Vec<Value>>>()
            .ok_or_else(|| why("raw reflection gloss light"))?;
        let picked = self.i32_of(probe).map_err(why)?;
        let slots = self.raw_slots(gather, picked).map_err(why)?;
        let zero = self.s.m.f32(0);
        let mut sum = vec![zero; light.len()];
        let mut total = zero;
        for (index, weight) in slots {
            let again = self.raw_repeat(b, first..i, &[(probe, index)], &light)?;
            let c = self.cur;
            let m = &mut self.s.m;
            for (sum, again) in sum.iter_mut().zip(again) {
                let part = m.bin(c, Bin::Mul, again, weight);
                *sum = m.bin(c, Bin::Add, *sum, part);
            }
            total = m.bin(c, Bin::Add, total, weight);
        }
        for (value, sum) in light.into_iter().zip(sum) {
            let mean = self.s.m.bin(self.cur, Bin::SDiv, sum, total);
            self.raw_put(value, mean);
        }
        self.raw.seen |= 4 << gloss;
        Ok(())
    }

    fn raw_slots(&mut self, gather: &Gather, picked: V) -> Result<Vec<(V, V)>, Why> {
        let mut slots = Vec::new();
        for (slot, (probe, weight)) in gather.probes.into_iter().zip(gather.weights).enumerate() {
            let index = self.raw_read(probe.0, Reg::V(probe.1))?;
            let weight = if slot == 0 {
                self.raw_entering(weight.0, Reg::V(weight.1))?
            } else {
                self.raw_read(weight.0, Reg::V(weight.1))?
            };
            let weight = self.as_float(weight);
            let c = self.cur;
            let m = &mut self.s.m;
            let (none, zero) = (m.i32(!0), m.f32(0));
            let heavy = m.cmp(c, pred::OGT, weight, zero);
            let real = m.cmp(c, pred::NE, index, none);
            slots.push((m.bin(c, Bin::And, heavy, real), index, weight));
        }
        let c = self.cur;
        let m = &mut self.s.m;
        let (zero, one) = (m.f32(0), m.f32(1.0f32.to_bits()));
        let some = slots[1..].iter().fold(slots[0].0, |some, slot| m.bin(c, Bin::Or, some, slot.0));
        let alone = m.select(c, some, zero, one);
        Ok(slots
            .into_iter()
            .zip([alone, zero, zero, zero])
            .map(|((valid, index, weight), other)| {
                (m.select(c, valid, index, picked), m.select(c, valid, weight, other))
            })
            .collect())
    }

    fn raw_walk(&mut self, at: usize, walk: Walk) -> Result<(), Why> {
        if at == walk.seed.0 {
            let seed = self.raw_value(at, walk.seed.1)?;
            let start = self.s.m.i32(Walk::START);
            self.raw_put_bits(seed, start);
            self.raw.seen |= 1;
            return Ok(());
        }
        let Some(index) = walk.places.iter().position(|place| place.0 == at) else {
            return Ok(());
        };
        let drawn = self.raw_value(at, walk.places[index].1)?;
        let own = self.i32_of(drawn)?;
        let frame = match walk.frame {
            Frame::Held(at, reg) => self.raw_read(at, reg)?,
            Frame::Constant { load, byte } => self.raw_constant(load, byte)?,
        };
        let place = walked_place(&mut RayWords(self), own, frame);
        self.raw_put_bits(drawn, place);
        if self.i32_of(drawn)? == place {
            self.raw.seen |= 2 << index;
        }
        Ok(())
    }

    fn raw_draw(&mut self, inst: &Inst, r: V) -> Result<V, Why> {
        if inst.name() != "v_or3_b32" {
            return Err("raw reflection repeated draw");
        }
        let word = self.host_word(RootType::Other(USER_SUN_RR), 0, 0);
        let seed = self.host_word(RootType::Other(USER_SUN_SEED), 0, 0);
        self.raw.seen |= 2;
        let shift = draw_shift(&mut RayWords(self), seed);
        let c = self.cur;
        let m = &mut self.s.m;
        let (on, still) = (m.i32(RR_ON), m.i32(0));
        let on = m.cmp(c, pred::EQ, word, on);
        let shift = m.select(c, on, shift, still);
        Ok(moved_draw(&mut RayWords(self), r, shift))
    }

    fn raw_constant(&mut self, at: usize, byte: i32) -> Result<V, Why> {
        let (b, i, mut load) = self
            .x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| {
                let i = block.insts.iter().position(|i| i.machine.offset == at)?;
                Some((b, i, block.insts[i].clone()))
            })
            .ok_or("raw reflection constants")?;
        let Fields::Smem { offset, .. } = &mut load.fields else {
            return Err("raw reflection scalar load");
        };
        *offset = byte;
        let before = self.capture.replace(Vec::new());
        let result = self.smem_lowered(&load, (b, i));
        let taken = std::mem::replace(&mut self.capture, before).unwrap_or_default();
        result?;
        match taken[..] {
            [word] => Ok(word),
            _ => Err("raw reflection constant size"),
        }
    }

    pub(super) fn raw_cycle(&mut self, inst: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(inst) {
            return Ok(r);
        }
        if self.raw.walks() && repeated_draw(self.raw.hash) == Some(inst.machine.offset) {
            return self.raw_draw(inst, r);
        }
        if self.raw.hashed() || self.raw.hash != OPAQUE
            || inst.machine.offset != 0x1930 || inst.name() != "v_and_or_b32"
        {
            return Ok(r);
        }
        let frame = self.raw_read(0x19dc, Reg::S(56))?;
        self.raw.seen |= 4;
        let c = self.cur;
        let m = &mut self.s.m;
        let (three, seven, mask) = (m.i32(3), m.i32(7), m.i32(127));
        let phase = m.bin(c, Bin::LShr, frame, three);
        let phase = m.bin(c, Bin::And, phase, seven);
        let [sx, sy] = [37, 89].map(|step| m.i32(step));
        let ox = m.bin(c, Bin::Mul, phase, sx);
        let oy = m.bin(c, Bin::Mul, phase, sy);
        let x = m.bin(c, Bin::Add, r, ox);
        let x = m.bin(c, Bin::And, x, mask);
        let y = m.bin(c, Bin::LShr, r, seven);
        let y = m.bin(c, Bin::Add, y, oy);
        let y = m.bin(c, Bin::And, y, mask);
        let y = m.bin(c, Bin::Shl, y, seven);
        Ok(m.bin(c, Bin::Or, y, x))
    }

    fn raw_water_xy(&mut self, inst: &Inst, table: usize) -> Result<(V, V), Why> {
        let load = self
            .x
            .p
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.machine.offset == table && i.name() == "buffer_load_format_x")
            .ok_or("water ray table")?;
        let word = inst
            .reads
            .iter()
            .find(|r| matches!(r.0, Reg::V(_)))
            .filter(|r| load.writes.contains(r))
            .ok_or("water ray word")?
            .1;
        let index = load
            .reads
            .iter()
            .find(|r| matches!(r.0, Reg::V(_)))
            .ok_or("water ray index")?
            .1;
        let (word, index) = (self.i32_of(word)?, self.i32_of(index)?);
        let Val::I32(group) = self.compute_id("groupId.i32", 94, 0) else {
            return Err("water ray group");
        };
        let thread = self.s.op(
            self.s.entry,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            self.s.t.i32,
            96,
            &[],
        );
        let c = self.cur;
        let m = &mut self.s.m;
        let (golden, eight) = (m.i32(0x9e37_79b9), m.i32(8));
        let x = m.bin(c, Bin::Mul, word, golden);
        let x = m.bin(c, Bin::Add, x, index);
        let y = m.bin(c, Bin::Shl, group, eight);
        let y = m.bin(c, Bin::Add, y, thread);
        Ok((x, y))
    }

    pub(super) fn raw_ray(&mut self, inst: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(inst) {
            return Ok(r);
        }
        let title = prepass(self.raw.hash);
        let hashed = self.raw.hashed().then(|| hashed_prepass(self.raw.hash)).flatten();
        let Some(cvt) = hashed.map(|p| p.cvt).or_else(|| title.map(|p| p.cvt)) else {
            return Ok(r);
        };
        let Some(channel) = cvt.iter().position(|&at| at == inst.machine.offset) else {
            return Ok(r);
        };
        if inst.name() != ["v_cvt_f32_ubyte0", "v_cvt_f32_ubyte1"][channel] {
            return Err("raw reflection byte conversion");
        }
        let (x, y, frame) = if let Some(pass) = hashed {
            let table = self.x.p.blocks.iter().flat_map(|b| &b.insts).find(|i| {
                i.machine.offset == pass.table && i.name() == "buffer_load_format_x"
            }).ok_or("raw reflection ray table")?;
            if !inst.reads.iter().any(|read| table.writes.contains(read)) {
                return Err("raw reflection ray pair");
            }
            let [(px, rx), (py, ry)] = pass.pixels;
            let x = self.raw_read(px, Reg::V(rx))?;
            let y = self.raw_read(py, Reg::V(ry))?;
            let attempt = self.raw_read(pass.attempt.0, Reg::S(pass.attempt.1))?;
            let frame = self.raw_read(pass.frame.0, Reg::S(pass.frame.1))?;
            (self.raw_attempt(x, attempt), y, frame)
        } else {
            let pass = title.ok_or("raw reflection prepass")?;
            let (x, y) = if self.raw.hash == OPAQUE {
                let x = self.raw_read(0x328, Reg::V(10))?;
                let y = self.raw_read(0x328, Reg::V(11))?;
                let attempt = self.raw_read(0x1a90, Reg::S(15))?;
                (self.raw_attempt(x, attempt), y)
            } else {
                self.raw_water_xy(inst, pass.table)?
            };
            let frame = self.raw_read(pass.frame.0, Reg::S(pass.frame.1))?;
            (x, y, frame)
        };
        let render = if self.raw.hashed() {
            self.host_word(RootType::Other(USER_SUN_SEED), 0, 0)
        } else {
            self.raw_constant(title.ok_or("raw reflection constants")?.constants, 0x308)?
        };
        let bits = ray_noise(&mut RayWords(self), x, y, frame, render)[channel];
        self.raw.seen |= 1 << channel;
        let c = self.cur;
        let f32t = self.s.t.f32;
        let m = &mut self.s.m;
        let u = m.cast(c, Cast::UiToFp, bits, f32t);
        let scale = m.f32((256.0f32 / 16_777_216.0).to_bits());
        let half = m.f32((-0.5f32).to_bits());
        let u = m.bin(c, Bin::Mul, u, scale);
        let noise = m.bin(c, Bin::Add, u, half);
        Ok(self.rr_reflection_word(noise, r))
    }

    fn raw_attempt(&mut self, x: V, attempt: V) -> V {
        let c = self.cur;
        let sixteen = self.s.m.i32(16);
        let attempt = self.s.m.bin(c, Bin::Shl, attempt, sixteen);
        self.s.m.bin(c, Bin::Xor, x, attempt)
    }

    fn rr_reflection_word(&mut self, selected: V, title: V) -> V {
        if !self.raw.hashed() {
            return selected;
        }
        let slot = reflection_noise_slot(self.raw.hash).expect("hashed reflection program");
        let word = self.host_word(RootType::Other(USER_SUN_RR), slot, 0);
        let on = self.s.m.i32(RR_ON);
        let enabled = self.s.m.cmp(self.cur, pred::EQ, word, on);
        self.s.m.select(self.cur, enabled, selected, title)
    }

    fn raw_reflects(&mut self, flags: (usize, u8), kinds: u32) -> Result<V, Why> {
        let flags = self.raw_read(flags.0, Reg::V(flags.1))?;
        let c = self.cur;
        let m = &mut self.s.m;
        let (kinds, zero) = (m.i32(kinds), m.i32(0));
        let kind = m.bin(c, Bin::And, flags, kinds);
        Ok(m.cmp(c, pred::NE, kind, zero))
    }

    fn raw_sign(&mut self, light: Averaged) -> Result<V, Why> {
        let own = self.raw_reflects(light.flags, 4)?;
        self.raw.seen |= 2;
        let c = self.cur;
        let m = &mut self.s.m;
        let [minus, plus] = [-1.0f32, 1.0].map(|sign| m.i32(sign.to_bits()));
        Ok(m.select(c, own, minus, plus))
    }

    fn raw_settled(&mut self, inst: &Inst, (at, memory): (usize, u8), seen: u8, r: V) -> Result<V, Why> {
        if inst.name() != "v_mul_legacy_f32" {
            return Err("raw reflection history cut");
        }
        let kept = self.raw_read(at, Reg::V(memory))?;
        let kept = self.as_float(kept);
        let word = self.host_word(RootType::Other(USER_SUN_RR), 0, 0);
        self.raw.seen |= seen;
        let c = self.cur;
        let on = self.s.m.i32(RR_ON);
        let on = self.s.m.cmp(c, pred::EQ, word, on);
        Ok(self.s.m.select(c, on, kept, r))
    }

    pub(super) fn raw_weight(&mut self, inst: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(inst) {
            return Ok(r);
        }
        let Some(light) = averaged(self.raw.hash) else {
            return Ok(r);
        };
        if self.raw.settles()
            && let Some(cut) = light.darkness.iter().position(|cut| inst.machine.offset == cut.0)
        {
            return self.raw_settled(inst, light.darkness[cut], 8 << cut, r);
        }
        if !self.raw.mixes() || inst.machine.offset != light.weight.0 {
            return Ok(r);
        }
        if inst.name() != "v_mul_legacy_f32" {
            return Err("raw reflection history weight");
        }
        let own = self.raw_reflects(light.flags, 4)?;
        let kept = self.raw_read(light.weight.0, Reg::V(light.weight.1))?;
        let kept = self.as_float(kept);
        self.raw.seen |= 4;
        Ok(self.s.m.select(self.cur, own, r, kept))
    }

    pub(super) fn raw_compare(&mut self, inst: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(inst) {
            return Ok(r);
        }
        if self.raw.mixes()
            && let Some(light) = reserve(self.raw.hash)
            && inst.machine.offset == light.compare
        {
            if inst.name() != "v_cmpx_eq_u32" {
                return Err("raw reflection light compare");
            }
            let flags = self.raw_read(light.flags.0, Reg::V(light.flags.1))?;
            self.raw.seen |= 1;
            let c = self.cur;
            let m = &mut self.s.m;
            let (shaded, zero) = (m.i32(7), m.i32(0));
            let class = m.bin(c, Bin::And, flags, shaded);
            return Ok(m.cmp(c, pred::EQ, class, zero));
        }
        if self.raw.mixes()
            && let Some(light) = averaged(self.raw.hash)
            && inst.machine.offset == light.compare
        {
            if inst.name() != "v_cmp_eq_u32" {
                return Err("raw reflection history compare");
            }
            self.raw.seen |= 1;
            return self.raw_reflects(light.flags, 7);
        }
        if self.raw.hash == CULL && inst.machine.offset == 0xa4c && inst.name() == "v_cmpx_ne_u32" {
            return self.raw_cull(r);
        }
        if self.raw.hash == MATERIAL
            && inst.name() == "v_cmp_gt_f32"
            && let Some(site) = DITHER.iter().position(|&at| inst.machine.offset == at)
        {
            let term = self.fsrc(inst, 0)?;
            let one = self.s.m.f32(1.0f32.to_bits());
            self.raw.seen |= 1 << site;
            let selected = self.s.m.cmp(self.cur, pred::OGE, term, one);
            return Ok(self.rr_reflection_word(selected, r));
        }
        Ok(r)
    }

    fn raw_count(&mut self) -> Result<V, Why> {
        let layer = self.raw_read(0x38, Reg::S(6))?;
        let c = self.cur;
        let m = &mut self.s.m;
        let mask = m.i32(u32::from(self.raw.keep));
        let (zero, two, three, seven) = (m.i32(0), m.i32(2), m.i32(3), m.i32(7));
        let valid = m.cmp(c, pred::IULT, layer, three);
        let index = m.bin(c, Bin::And, layer, three);
        let shift = m.bin(c, Bin::Shl, index, two);
        let code = m.bin(c, Bin::LShr, mask, shift);
        let code = m.bin(c, Bin::And, code, seven);
        Ok(m.select(c, valid, code, zero))
    }

    pub(super) fn raw_tag(&mut self, inst: &Inst, r: V) -> Result<V, Why> {
        if !self.raw.applies(inst) {
            return Ok(r);
        }
        if self.raw.mixes()
            && let Some(light) = averaged(self.raw.hash)
            && inst.machine.offset == light.sign
        {
            return self.raw_sign(light);
        }
        if self.raw.hash != CULL || inst.machine.offset != 0xb94 || inst.name() != "v_cndmask_b32" {
            return Ok(r);
        }
        self.raw.seen |= 2;
        if [0, 4, 8]
            .iter()
            .all(|shift| (self.raw.keep >> shift) & 7 <= 4)
        {
            return Ok(r);
        }
        let count = self.raw_count()?;
        let v21 = self.raw_read(0xa3c, Reg::V(21))?;
        let c = self.cur;
        let m = &mut self.s.m;
        let [one, two, three, four, five, six] = [1, 2, 3, 4, 5, 6].map(|n| m.i32(n));
        let adaptive = m.cmp(c, pred::IUGT, count, four);
        let low = m.cmp(c, pred::EQ, count, five);
        let medium = m.cmp(c, pred::EQ, count, six);
        let tier = m.bin(c, Bin::Sub, v21, one);
        let tier = m.bin(c, Bin::And, tier, three);
        let cap = m.cmp(c, pred::IUGT, tier, two);
        let capped = m.select(c, cap, two, tier);
        let plus = m.bin(c, Bin::Add, capped, one);
        let tag = m.select(c, low, capped, tier);
        let tag = m.select(c, medium, plus, tag);
        let clear = m.i32(!0x0300_0000);
        let shift = m.i32(24);
        let base = m.bin(c, Bin::And, r, clear);
        let tag = m.bin(c, Bin::Shl, tag, shift);
        let tagged = m.bin(c, Bin::Or, base, tag);
        Ok(m.select(c, adaptive, tagged, r))
    }

    fn raw_cull(&mut self, r: V) -> Result<V, Why> {
        let count = self.raw_count()?;
        self.raw.seen |= 1;
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let override_active = self.s.m.cmp(c, pred::NE, count, zero);
        if [0, 4, 8]
            .iter()
            .all(|shift| matches!((self.raw.keep >> shift) & 7, 0 | 4))
        {
            let yes = self.s.m.bool(true);
            return Ok(self.s.m.select(c, override_active, yes, r));
        }
        let px = self.raw_read(0x19c, Reg::V(2))?;
        let py = self.raw_read(0x1a0, Reg::V(3))?;
        let v21 = self.raw_read(0xa3c, Reg::V(21))?;
        let frame = self.raw_constant(0x9a8, 0x308)?;
        let c = self.cur;
        let m = &mut self.s.m;
        let [one, two, three, four, five, six, seven, fifteen, sixteen] =
            [1, 2, 3, 4, 5, 6, 7, 15, 16].map(|n| m.i32(n));
        let is_adapt_lo = m.cmp(c, pred::EQ, count, five);
        let is_adapt_med = m.cmp(c, pred::EQ, count, six);
        let is_adapt_hi = m.cmp(c, pred::EQ, count, seven);
        let is_adapt_sub = m.bin(c, Bin::Or, is_adapt_lo, is_adapt_med);
        let bx = m.bin(c, Bin::LShr, px, one);
        let by = m.bin(c, Bin::LShr, py, one);
        let cyc4 = m.bin(c, Bin::LShr, frame, two);
        let cyc16 = m.bin(c, Bin::LShr, frame, four);
        let cycle = m.select(c, is_adapt_sub, cyc16, cyc4);
        let bx_hi = m.bin(c, Bin::Shl, bx, sixteen);
        let coord = m.bin(c, Bin::Or, bx_hi, by);
        let k_golden = m.i32(0x9e37_79b9);
        let k_tag = m.i32(0x424c_4b53);
        let k_super_tag = m.i32(0x5355_5052);
        let k_mul1 = m.i32(0x21f0_aaad);
        let k_mul2 = m.i32(0xf35a_2d97);
        let mask16 = m.i32(0xffff);
        let seventeen = m.i32(17);
        let eighteen = m.i32(18);
        let lx = m.bin(c, Bin::And, px, one);
        let ly = m.bin(c, Bin::And, py, one);
        let sbx = m.bin(c, Bin::LShr, bx, one);
        let sby = m.bin(c, Bin::LShr, by, one);
        let sbx_hi = m.bin(c, Bin::Shl, sbx, sixteen);
        let scoord = m.bin(c, Bin::Or, sbx_hi, sby);
        let slx = m.bin(c, Bin::And, bx, one);
        let sly = m.bin(c, Bin::And, by, one);
        let mut s4_perm = |coord: V, cyc: V, tag: V, lx: V, ly: V| {
            let mut rng = m.bin(c, Bin::Xor, coord, k_golden);
            for mix in [cyc, tag] {
                let l6 = m.bin(c, Bin::Shl, rng, six);
                let r2 = m.bin(c, Bin::LShr, rng, two);
                let sum = m.bin(c, Bin::Add, mix, l6);
                let sum = m.bin(c, Bin::Add, sum, r2);
                rng = m.bin(c, Bin::Xor, rng, sum);
            }
            let s1 = m.bin(c, Bin::LShr, rng, sixteen);
            rng = m.bin(c, Bin::Xor, rng, s1);
            rng = m.bin(c, Bin::Mul, rng, k_mul1);
            let s2 = m.bin(c, Bin::LShr, rng, fifteen);
            rng = m.bin(c, Bin::Xor, rng, s2);
            rng = m.bin(c, Bin::Mul, rng, k_mul2);
            let s3 = m.bin(c, Bin::LShr, rng, fifteen);
            let h = m.bin(c, Bin::Xor, rng, s3);
            let h_lo = m.bin(c, Bin::And, h, mask16);
            let h_x3 = m.bin(c, Bin::Mul, h_lo, three);
            let pairing = m.bin(c, Bin::LShr, h_x3, sixteen);
            let p_is_0 = m.cmp(c, pred::EQ, pairing, zero);
            let p_is_1 = m.cmp(c, pred::EQ, pairing, one);
            let diag = m.bin(c, Bin::Xor, lx, ly);
            let hi_raw = m.select(c, p_is_1, lx, diag);
            let hi_raw = m.select(c, p_is_0, ly, hi_raw);
            let lo_raw = m.select(c, p_is_0, lx, ly);
            let b16 = m.bin(c, Bin::LShr, h, sixteen);
            let b16 = m.bin(c, Bin::And, b16, one);
            let hi = m.bin(c, Bin::Xor, hi_raw, b16);
            let hi_is_0 = m.cmp(c, pred::EQ, hi, zero);
            let b17 = m.bin(c, Bin::LShr, h, seventeen);
            let b18 = m.bin(c, Bin::LShr, h, eighteen);
            let flip_lo = m.select(c, hi_is_0, b17, b18);
            let flip_lo = m.bin(c, Bin::And, flip_lo, one);
            let lo = m.bin(c, Bin::Xor, lo_raw, flip_lo);
            let hi_shl = m.bin(c, Bin::Shl, hi, one);
            m.bin(c, Bin::Or, hi_shl, lo)
        };
        let quarter = s4_perm(coord, cycle, k_tag, lx, ly);
        let super_q = s4_perm(scoord, cycle, k_super_tag, slx, sly);
        let tier_raw = m.bin(c, Bin::Sub, v21, one);
        let adapt_tier = m.bin(c, Bin::And, tier_raw, three);
        let hi_count = m.bin(c, Bin::Add, adapt_tier, one);
        let eff_c4 = m.select(c, is_adapt_hi, hi_count, count);
        let f_step = m.bin(c, Bin::Mul, frame, eff_c4);
        let slot_raw = m.bin(c, Bin::Sub, quarter, f_step);
        let slot = m.bin(c, Bin::And, slot_raw, three);
        let sub4 = m.cmp(c, pred::IULT, slot, eff_c4);
        let f_par = m.bin(c, Bin::And, frame, one);
        let f_par2 = m.bin(c, Bin::Shl, f_par, one);
        let s8_raw = m.bin(c, Bin::Sub, super_q, f_par2);
        let s8 = m.bin(c, Bin::And, s8_raw, three);
        let s8_ok = m.cmp(c, pred::IULT, s8, two);
        let f_half = m.bin(c, Bin::LShr, frame, one);
        let q8_raw = m.bin(c, Bin::Sub, quarter, f_half);
        let q8 = m.bin(c, Bin::And, q8_raw, three);
        let q8_ok = m.cmp(c, pred::EQ, q8, zero);
        let sub8 = m.bin(c, Bin::And, s8_ok, q8_ok);
        let s16_raw = m.bin(c, Bin::Sub, super_q, frame);
        let s16 = m.bin(c, Bin::And, s16_raw, three);
        let s16_ok = m.cmp(c, pred::EQ, s16, zero);
        let q16_raw = m.bin(c, Bin::Sub, quarter, cyc4);
        let q16 = m.bin(c, Bin::And, q16_raw, three);
        let q16_ok = m.cmp(c, pred::EQ, q16, zero);
        let sub16 = m.bin(c, Bin::And, s16_ok, q16_ok);
        let q4_raw = m.bin(c, Bin::Sub, quarter, frame);
        let q4 = m.bin(c, Bin::And, q4_raw, three);
        let sub_q = m.cmp(c, pred::EQ, q4, zero);
        let f_dbl = m.bin(c, Bin::Shl, frame, one);
        let h4_raw = m.bin(c, Bin::Sub, quarter, f_dbl);
        let h4 = m.bin(c, Bin::And, h4_raw, three);
        let sub_h = m.cmp(c, pred::IULT, h4, two);
        let cap_lo = m.cmp(c, pred::IUGT, adapt_tier, two);
        let tag_lo = m.select(c, cap_lo, two, adapt_tier);
        let cap_med = m.cmp(c, pred::IUGT, hi_count, three);
        let tag_med = m.select(c, cap_med, three, hi_count);
        let tag = m.select(c, is_adapt_med, tag_med, tag_lo);
        let tag_is_1 = m.cmp(c, pred::EQ, tag, one);
        let tag_is_2 = m.cmp(c, pred::EQ, tag, two);
        let tag_is_3 = m.cmp(c, pred::EQ, tag, three);
        let sub_adapt = m.select(c, tag_is_1, sub8, sub16);
        let sub_adapt = m.select(c, tag_is_2, sub_q, sub_adapt);
        let sub_adapt = m.select(c, tag_is_3, sub_h, sub_adapt);
        let traced = m.select(c, is_adapt_sub, sub_adapt, sub4);
        Ok(m.select(c, override_active, traced, r))
    }
}

#[cfg(test)]
thread_local! {
    static RESTORE: std::cell::Cell<&'static [usize]> = const { std::cell::Cell::new(&[]) };
}

#[cfg(test)]
mod tests {
    struct Cpu;

    impl Words for Cpu {
        type W = u32;

        fn word(&mut self, value: u32) -> u32 {
            value
        }

        fn op(&mut self, op: WordOp, a: u32, b: u32) -> u32 {
            match op {
                WordOp::Add => a.wrapping_add(b),
                WordOp::Mul => a.wrapping_mul(b),
                WordOp::Shl => a << b,
                WordOp::LShr => a >> b,
                WordOp::Or => a | b,
                WordOp::Xor => a ^ b,
                WordOp::And => a & b,
            }
        }
    }

    #[test]
    fn the_draw_starts_where_the_title_does_and_lands_far_from_its_latest_places() {
        assert_eq!(draw_shift(&mut Cpu, 0), 0);
        for seed in 0..64 {
            assert_eq!(draw_shift(&mut Cpu, seed), draw_shift(&mut Cpu, seed & !7), "{seed}");
        }
        let place = |cycle: u32| {
            let shift = draw_shift(&mut Cpu, cycle * 8);
            assert!(shift < 1 << 14, "{cycle}");
            [shift & 0x7f, shift >> 7]
        };
        let apart = |a: u32, b: u32| {
            let along = a.abs_diff(b);
            along.min(128 - along)
        };
        for cycle in (0..4096).chain(u32::MAX / 8 - 64..=u32::MAX / 8) {
            let [x, y] = place(cycle);
            for before in cycle.saturating_sub(8)..cycle {
                let [u, v] = place(before);
                let far = apart(x, u).max(apart(y, v));
                assert!(far >= 16, "{before} and {cycle} are {far} texels apart");
            }
        }
    }

    #[test]
    fn a_moved_draw_reads_the_same_leaf_from_the_shifted_place() {
        for cycle in [0, 1, 2, 7, 100, 4095] {
            let shift = draw_shift(&mut Cpu, cycle * 8);
            let (right, down) = (shift & 127, shift >> 7);
            for leaf in 0..8 {
                for (x, y) in (0..128).flat_map(|y| (0..128).map(move |x| (x, y))) {
                    let index = |x: u32, y: u32| leaf << 14 | (y & 127) << 7 | (x & 127);
                    let moved = moved_draw(&mut Cpu, index(x, y), shift);
                    assert_eq!(moved, index(x + right, y + down), "{cycle} {leaf} {x} {y}");
                }
            }
        }
    }

    #[test]
    fn a_round_of_the_walk_looks_from_every_part_of_the_tile() {
        let spot = |place: u32| [0x3f41_3fa9, 0x3f11_e10d].map(|step| (0.5 + place as f32 * f32::from_bits(step)).fract());
        for own in 0..Walk::PLACES {
            for start in 0..32 {
                let mut parts = [0; 4];
                for frame in start..start + Walk::ROUND {
                    let [x, y] = spot(walked_place(&mut Cpu, own, frame));
                    parts[usize::from(x >= 0.5) + 2 * usize::from(y >= 0.5)] += 1;
                }
                assert!(parts.iter().all(|&looks| (2..=6).contains(&looks)), "{own} {start} {parts:?}");
                let again = walked_place(&mut Cpu, own, start + Walk::ROUND);
                assert_eq!(walked_place(&mut Cpu, own, start), again, "{own} {start}");
            }
            assert_eq!(walked_place(&mut Cpu, own, 0), own);
        }
    }

    #[test]
    fn the_walk_stands_where_the_title_draws_and_counts_the_frames_it_draws_with() {
        let Some(dir) = std::env::var_os("LARP_CORPUS_DXBC_DIR").map(std::path::PathBuf::from) else {
            eprintln!("Skipping the sites of the walk without the title corpus");
            return;
        };
        for hash in [PROBE_PLACES, EXTRA_PROBE_PLACES] {
            let bytes = std::fs::read(dir.join(format!("{hash:016x}.dxbc"))).unwrap();
            let program = crate::emit::translated_program(&crate::Container::parse(&bytes).unwrap()).unwrap();
            let code: Vec<(usize, String)> = crate::gfx10::decode(&program.code)
                .unwrap()
                .iter()
                .map(|inst| (inst.offset, inst.text(program.wave64)))
                .collect();
            let made = |before: usize, reg: &str| {
                let written = |text: &str| text.split_once(' ').is_some_and(|(_, to)| to.starts_with(&format!("{reg},")));
                let (at, text) = code.iter().rev().find(|(at, text)| *at < before && written(text)).unwrap();
                (*at, text.as_str())
            };
            let name = |reg| match reg {
                Reg::S(at) => format!("s{at}"),
                Reg::V(at) => format!("v{at}"),
                Reg::Scc => unreachable!(),
            };
            let walk = walk(hash).unwrap();
            for (at, reg) in walk.places {
                let (_, text) = made(at, &name(reg));
                assert!(text.contains("_and_b32 ") && text.contains(" 63"), "{hash:016x} {at:#x}: {text}");
            }
            let seed = name(walk.seed.1);
            let (added, text) = made(walk.seed.0, &seed);
            assert!(text.starts_with("s_add_i32 "), "{hash:016x}: {text}");
            let (mixed, text) = made(added, &seed);
            let frame = text.strip_prefix(&format!("s_mul_i32 {seed}, ")).and_then(|from| from.split_once(',')).unwrap().0;
            let (loaded, text) = made(mixed, frame);
            let constants = |text: &str| text.split_once(", ").unwrap().1.split_once(", ").unwrap().0.to_owned();
            assert!(text.starts_with("s_buffer_load_dword "), "{hash:016x}: {text}");
            match walk.frame {
                Frame::Held(at, reg) => assert_eq!(made(at, &name(reg)).0, loaded, "{hash:016x}"),
                Frame::Constant { load, byte } => {
                    let like = &code.iter().find(|(at, _)| *at == load).unwrap().1;
                    assert_eq!(constants(like), constants(text), "{hash:016x}");
                    assert!(text.ends_with(&format!("{byte:#08x}")), "{hash:016x}: {text}");
                }
            }
        }
    }

    #[test]
    fn rr_hashed_noise_is_uniform_and_breaks_the_eight_frame_repeat() {
        let mut bins = [[0usize; 64]; 2];
        let mut covariance = [[0.0f64; 64]; 2];
        let mut pairs = 0usize;
        let mut old_lag_eight = 0usize;
        for pixel in 0..8192u32 {
            let attempt = pixel & 3;
            let x = (pixel % 256) ^ (attempt << 16);
            let y = pixel / 256;
            let draws = std::array::from_fn::<_, 128, _>(|render| {
                let frame = render as u32;
                ray_noise(&mut Cpu, x, y, frame, frame)
            });
            for draw in draws {
                for (column, bits) in bins.iter_mut().zip(draw) {
                    assert!(bits < 1 << 24);
                    column[(bits >> 18) as usize] += 1;
                }
            }
            for render in 0..64 {
                let stock = |f: u32| f.wrapping_sub(attempt) & 7;
                old_lag_eight += usize::from(stock(render as u32) == stock(render as u32 + 8));
                pairs += 1;
                for lag in 1..=64 {
                    assert_ne!(draws[render], draws[render + lag]);
                    for (channel, values) in covariance.iter_mut().enumerate() {
                        let unit = |w: u32| f64::from(w) / f64::from(1 << 24) - 0.5;
                        values[lag - 1] += unit(draws[render][channel]) * unit(draws[render + lag][channel]);
                    }
                }
            }
        }
        assert_eq!(old_lag_eight, pairs, "the stock index repeats at lag 8");
        for channel in 0..2 {
            let expected = (8192 * 128 / 64) as f64;
            let chi_squared = bins[channel].iter()
                .map(|&observed| (observed as f64 - expected).powi(2) / expected).sum::<f64>();
            assert!(chi_squared < 120.0, "channel {channel}: chi-squared {chi_squared}");
            for (lag, value) in covariance[channel].into_iter().enumerate() {
                let correlation = value * 12.0 / pairs as f64;
                assert!(correlation.abs() < 0.015, "channel {channel}: lag {} correlation {correlation}", lag + 1);
            }
        }
    }

    use super::*;
    use crate::emit::{translate, translate_rr_raw, with_static_view_promo};

    #[test]
    fn rr_raw_sites_are_inert_outside_the_scope() {
        for hash in RR_RAW {
            let _hash = crate::emit::by_hash::enter_hash(hash);
            assert_eq!(Sites::current(), Sites::default(), "{hash:016x}");
            with_rr_raw(RrRaw::default(), || assert_eq!(Sites::current().hash, hash));
            assert_eq!(Sites::current(), Sites::default(), "{hash:016x}");
        }
    }

    fn untouched<R>(f: impl FnOnce() -> R) -> R {
        use crate::with_translation_setting as with;
        let off = Some(false);
        with(&WALK_ASKED, off, || with(&MEANS_ASKED, off, || with(&MIXES_ASKED, off, || with(&SETTLES_ASKED, off, f))))
    }

    #[test]
    fn the_light_programs_are_changed_with_no_switch_set() {
        let Some(dir) = std::env::var_os("LARP_CORPUS_DXBC_DIR").map(std::path::PathBuf::from) else {
            eprintln!("Skipping the changed light without the title corpus");
            return;
        };
        for hash in [LIGHT_IN_TIME, PROBES, THIN_PROBES, PROBE_PLACES, EXTRA_PROBE_PLACES, CONES] {
            let bytes = std::fs::read(dir.join(format!("{hash:016x}.dxbc"))).unwrap();
            let stock = untouched(|| crate::emit::translate_pc(&bytes)).unwrap();
            let shipped = crate::emit::translate_pc(&bytes).unwrap();
            assert!(shipped.dxil != stock.dxil, "{hash:016x}");
        }
    }

    #[test]
    fn the_light_edits_touch_only_their_own_sites() {
        let Some(dir) = std::env::var_os("LARP_CORPUS_DXBC_DIR").map(std::path::PathBuf::from) else {
            eprintln!("Skipping the sites of the light without the title corpus");
            return;
        };
        if crate::emit::shader_opt() != 0 {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .env("LARP_SHADER_OPT", "0")
                .arg("the_light_edits_touch_only_their_own_sites")
                .output()
                .unwrap();
            let said = [&child.stdout, &child.stderr].map(|text| String::from_utf8_lossy(text).into_owned());
            assert!(child.status.success() && said[0].contains("1 passed"), "{}{}", said[0], said[1]);
            return;
        }
        let placed: [(u64, &'static [usize]); 6] = [
            (PROBE_PLACES, &[0x1d0, 0x270, 0x788]),
            (EXTRA_PROBE_PLACES, &[0x10a0, 0x1100, 0x2a15c]),
            (CONES, &[0x230, 0x1210]),
            (PROBES, &[0x3b0, 0x1ff4, 0x24b0, 0x27f0]),
            (THIN_PROBES, &[0x1090, 0x2cd4, 0x31b8, 0x34f8]),
            (LIGHT_IN_TIME, &[0x102c, 0x1098, 0x1200, 0x13b0, 0x15bc]),
        ];
        let repeated = REPEATED_DRAWS
            .iter()
            .filter(|draw| ![CONES, PROBES, THIN_PROBES].contains(&draw.0))
            .map(|draw| (draw.0, std::slice::from_ref(&draw.1)));
        crate::with_translation_setting(&TEST_HOST_WAVE, Some(32), || {
            with_static_view_promo(true, || {
                for (hash, sites) in placed.into_iter().chain(repeated) {
                    let bytes = std::fs::read(dir.join(format!("{hash:016x}.dxbc"))).unwrap();
                    let stock = untouched(|| translate(&bytes)).unwrap();
                    let restored = |list| crate::with_translation_setting(&RESTORE, list, || translate(&bytes));
                    assert!(restored(sites).unwrap().dxil == stock.dxil, "unrelated edit in {hash:016x}");
                    assert!(restored(&[]).unwrap().dxil != stock.dxil, "no change in {hash:016x}");
                    if sites.len() > 1 {
                        for cut in sites.chunks(1) {
                            assert!(restored(cut).is_err(), "{cut:x?} left out passes for {hash:016x}");
                        }
                    }
                }
            })
        });
    }

    #[test]
    fn the_bindless_light_takes_the_two_words_of_the_moved_draw() {
        let Some(dir) = std::env::var_os("LARP_CORPUS_DXBC_DIR").map(std::path::PathBuf::from) else {
            eprintln!("Skipping the bindless light without the title corpus");
            return;
        };
        crate::emit::set_host_max_wave(32);
        for (hash, words) in [(CONES, 1), (PROBES, 1), (THIN_PROBES, 1), (PROBE_PLACES, 0), (EXTRA_PROBE_PLACES, 0)] {
            let bytes = std::fs::read(dir.join(format!("{hash:016x}.dxbc"))).unwrap();
            let stock = untouched(|| crate::emit::translate_pc(&bytes)).unwrap();
            let walked = crate::emit::translate_pc(&bytes).unwrap();
            let count = |plan: &crate::emit::PcTranslatePlan, kind| {
                plan.pass_cbv_words.iter().filter(|word| word.root == RootType::Other(kind) && word.slot == 0).count()
            };
            for kind in [USER_SUN_RR, USER_SUN_SEED] {
                assert_eq!((count(&stock, kind), count(&walked, kind)), (0, words), "{hash:016x} {kind:#x}");
            }
            assert!(stock.dxil != walked.dxil, "{hash:016x}");
            assert_eq!(stock.source_bindings, walked.source_bindings, "{hash:016x}");
        }
    }

    #[test]
    fn rr_raw_restoring_only_the_named_sites_reproduces_stock() {
        let dir = std::env::var_os("LARP_CORPUS_DXBC_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "./fixtures/shader-db/corpus-full-26k".into());
        if !dir.is_dir() {
            assert!(
                std::env::var("LARP_RR_RAW_REQUIRE").as_deref() != Ok("1")
                    && std::env::var_os("LARP_CORPUS_DXBC_DIR").is_none(),
                "missing title corpus at {}",
                dir.display()
            );
            eprintln!("Skipping raw site comparison without the title corpus");
            return;
        }
        if crate::emit::shader_opt() != 0 {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .env("LARP_SHADER_OPT", "0")
                .arg("rr_raw_restoring_only_the_named_sites_reproduces_stock")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
            return;
        }
        let sites: [(u64, &'static [usize]); 5] = [
            (OPAQUE, &[0x1930, 0x1ab8, 0x1abc]),
            (WATER, &[0x6e8, 0x6ec]),
            (WATER_SSR, &[0x818, 0x81c]),
            (CULL, &[0xa4c, 0xb94]),
            (
                MATERIAL,
                &[
                    0x334c, 0x3408, 0x34b8, 0x3730, 0x37dc, 0x3a68, 0x3b14, 0x3bc4,
                ],
            ),
        ];
        crate::with_translation_setting(&TEST_HOST_WAVE, Some(32), || {
            with_static_view_promo(true, || {
                for (h, offsets) in sites {
                    let bytes = std::fs::read(dir.join(format!("{h:016x}.dxbc"))).unwrap();
                    let stock = translate(&bytes).unwrap();
                    let restored = |list| {
                        crate::with_translation_setting(&RESTORE, list, || {
                            translate_rr_raw(&bytes, RrRaw { keep: 0x744 })
                        })
                    };
                    let same = |s: &crate::emit::HostShader| s.dxil == stock.dxil;
                    assert!(
                        same(&restored(offsets).unwrap()),
                        "unrelated edit in {h:016x}"
                    );
                    assert!(!same(&restored(&[]).unwrap()), "no change in {h:016x}");
                    if h == MATERIAL {
                        let shifted: &'static [usize] = &[
                            0x3350, 0x3408, 0x34b8, 0x3730, 0x37dc, 0x3a68, 0x3b14, 0x3bc4,
                        ];
                        assert!(restored(shifted).is_err(), "missed material compare");
                    }
                }
            })
        });
    }
}
