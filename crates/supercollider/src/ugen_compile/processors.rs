use super::*;

impl<'r> GraphBuilder<'r> {
    #[inline(never)]
    pub(super) fn eval_ugen_ctor_mid(
        &mut self,
        class: &str,
        rate: Rate,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        match class {
            "Klank" | "DynKlank" => {
                // `Klank.ar(`[[freqs], [amps], [ringtimes]], input, freqscale, freqoffset, decayscale)`
                // In SC3, `DynKlank` expands to a sum of `Ringz` (2x `Klank`'s 0.25x gain).
                let input = self.arg_or_const(args, 1, "input", 0.0, span)?;
                let freq_scale = self.arg_or_const(args, 2, "freqscale", 1.0, span)?;
                let freq_offset = self.arg_or_const(args, 3, "freqoffset", 0.0, span)?;
                let decay_scale = self.arg_or_const(args, 4, "decayscale", 1.0, span)?;
                let fs = freq_scale.first();
                let fo = freq_offset.first();
                let ds = decay_scale.first();
                // Evaluate the spec once; compile statically to `UgenOp::Klank` only when all
                // mode entries are literal constants (not `Param`s) and `freqoffset` is constant 0.
                let (freqs, amps, decays) = find_arg(args, 0, "specificationsArrayRef")
                    .map(|e| self.extract_dynamic_bank_spec(e, span))
                    .transpose()?
                    .unwrap_or_default();
                let all_const = freqs.len() <= MAX_KLANK_MODES
                    && freqs.iter().all(|&id| self.const_val(id).is_some())
                    && amps.iter().all(|&id| self.const_val(id).is_some())
                    && decays.iter().all(|&id| self.const_val(id).is_some())
                    && self.const_val(fo).is_some_and(|v| v.abs() <= 1e-9);
                if !all_const {
                    let bank_gain = if class == "DynKlank" { 1.0 } else { 0.5 };
                    let bg_id = self.push_const(bank_gain, span)?;
                    let def_dec = self.push_const(1.0, span)?;
                    let chs = input.channels();
                    let mut out_chs = Vec::with_capacity(chs.len());
                    for inp in chs {
                        let mut acc: Option<usize> = None;
                        for (i, f0) in freqs.iter().copied().enumerate() {
                            let f_sc = self.push(rate, UgenOp::Mul(f0, fs), span)?;
                            let f = self.push(rate, UgenOp::Add(f_sc, fo), span)?;
                            let d0 = decays.get(i).copied().unwrap_or(def_dec);
                            let dec = self.push(rate, UgenOp::Mul(d0, ds), span)?;
                            let rz = self.push(
                                rate,
                                UgenOp::Ringz {
                                    input: inp,
                                    freq: f,
                                    decay: dec,
                                },
                                span,
                            )?;
                            let scaled = if let Some(&a_id) = amps.get(i) {
                                let t = self.push(rate, UgenOp::Mul(rz, a_id), span)?;
                                self.push(rate, UgenOp::Mul(t, bg_id), span)?
                            } else {
                                self.push(rate, UgenOp::Mul(rz, bg_id), span)?
                            };
                            acc = Some(match acc {
                                Some(prev) => self.push(rate, UgenOp::Add(prev, scaled), span)?,
                                None => scaled,
                            });
                        }
                        out_chs.push(match acc {
                            Some(id) => id,
                            None => self.push_const(0.0, span)?,
                        });
                    }
                    return Ok(match Signal::from_ids(out_chs) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, span)?),
                    });
                }
                let freq_vals: Vec<f64> = if freqs.is_empty() {
                    vec![440.0, 880.0]
                } else {
                    freqs.iter().filter_map(|&id| self.const_val(id)).collect()
                };
                let amp_scale = if class == "DynKlank" { 2.0 } else { 1.0 };
                let modes: Vec<KlankMode> = freq_vals
                    .into_iter()
                    .take(MAX_KLANK_MODES)
                    .enumerate()
                    .map(|(i, freq)| KlankMode {
                        freq: freq.max(20.0),
                        amp: amps
                            .get(i)
                            .and_then(|&id| self.const_val(id))
                            .unwrap_or(1.0)
                            * amp_scale,
                        decay: decays
                            .get(i)
                            .and_then(|&id| self.const_val(id))
                            .unwrap_or(1.0)
                            .max(0.005),
                    })
                    .collect();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Klank {
                    input: i,
                    modes: modes.clone(),
                    freq_scale: fs,
                    decay_scale: ds,
                })
            }
            "GrainSin" => {
                // `GrainSin.ar(numChannels, trigger, dur, freq, pan, envbufnum, maxGrains, mul, add)`
                let num_ch = self
                    .const_arg_num(args, 0, "numChannels", 1.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.1, span)?;
                let freq = self.arg_or_const(args, 3, "freq", 440.0, span)?;
                let pan = self.arg_or_const(args, 4, "pan", 0.0, span)?;
                self.with_mul_add(args, 7, span, |b| {
                    let id = b.push(
                        rate,
                        UgenOp::GrainSin {
                            trig: trig.first(),
                            dur: dur.first(),
                            freq: freq.first(),
                        },
                        span,
                    )?;
                    if num_ch >= 2 {
                        b.emit_pan2_stereo(id, pan.first(), rate, span)
                    } else {
                        Ok(Signal::Mono(id))
                    }
                })
            }
            "GrainFM" => {
                // `GrainFM.ar(numChannels, trigger, dur, carfreq, modfreq, index, pan, envbufnum, maxGrains, mul, add)`
                let num_ch = self
                    .const_arg_num(args, 0, "numChannels", 1.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.1, span)?;
                let car = self.arg_or_const(args, 3, "carfreq", 440.0, span)?;
                let modf = self.arg_or_const(args, 4, "modfreq", 200.0, span)?;
                let index = self.arg_or_const(args, 5, "index", 1.0, span)?;
                let pan = self.arg_or_const(args, 6, "pan", 0.0, span)?;
                self.with_mul_add(args, 9, span, |b| {
                    let id = b.push(
                        rate,
                        UgenOp::GrainFM {
                            trig: trig.first(),
                            dur: dur.first(),
                            car_freq: car.first(),
                            mod_freq: modf.first(),
                            index: index.first(),
                        },
                        span,
                    )?;
                    if num_ch >= 2 {
                        b.emit_pan2_stereo(id, pan.first(), rate, span)
                    } else {
                        Ok(Signal::Mono(id))
                    }
                })
            }
            "GrainBuf" => {
                // `GrainBuf.ar(numChannels, trigger, dur, sndbuf, rate, pos, interp, pan, envbufnum, maxGrains, mul, add)`
                let num_ch = self
                    .const_arg_num(args, 0, "numChannels", 1.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.1, span)?;
                let bufnum = self.arg_or_const(args, 3, "sndbuf", 0.0, span)?;
                let g_rate = self.arg_or_const(args, 4, "rate", 1.0, span)?;
                let pos = self.arg_or_const(args, 5, "pos", 0.0, span)?;
                let pan = self.arg_or_const(args, 7, "pan", 0.0, span)?;
                self.with_mul_add(args, 10, span, |b| {
                    let id = b.push(
                        rate,
                        UgenOp::GrainBuf {
                            trig: trig.first(),
                            dur: dur.first(),
                            bufnum: bufnum.first(),
                            rate: g_rate.first(),
                            pos: pos.first(),
                        },
                        span,
                    )?;
                    if num_ch >= 2 {
                        b.emit_pan2_stereo(id, pan.first(), rate, span)
                    } else {
                        Ok(Signal::Mono(id))
                    }
                })
            }
            "TGrains" => {
                let num_ch = self
                    .const_arg_num(args, 0, "numChannels", 2.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let bufnum = self.arg_or_const(args, 2, "bufnum", 0.0, span)?;
                let g_rate = self.arg_or_const(args, 3, "rate", 1.0, span)?;
                let center_pos = self.arg_or_const(args, 4, "centerPos", 0.0, span)?;
                let dur = self.arg_or_const(args, 5, "dur", 0.1, span)?;
                let pan = self.arg_or_const(args, 6, "pan", 0.0, span)?;
                let amp = self.arg_or_const(args, 7, "amp", 0.1, span)?;
                let b = bufnum.first();
                let bdur = self.push(Rate::Scalar, UgenOp::BufDur { bufnum: b }, span)?;
                let eps = self.push_const(1e-4, span)?;
                let safe_dur = self.push(Rate::Scalar, UgenOp::Max(bdur, eps), span)?;
                let pos = self.push(
                    Rate::Control,
                    UgenOp::Div(center_pos.first(), safe_dur),
                    span,
                )?;
                let raw = self.push(
                    rate,
                    UgenOp::GrainBuf {
                        trig: trig.first(),
                        dur: dur.first(),
                        bufnum: b,
                        rate: g_rate.first(),
                        pos,
                    },
                    span,
                )?;
                let scaled = self.push(rate, UgenOp::Mul(raw, amp.first()), span)?;
                if num_ch == 1 {
                    Ok(Signal::Mono(scaled))
                } else {
                    let one = self.push_const(1.0, span)?;
                    let frac_pi_4 = self.push_const(std::f64::consts::FRAC_PI_4, span)?;
                    let p_plus = self.push(Rate::Control, UgenOp::Add(pan.first(), one), span)?;
                    let angle = self.push(Rate::Control, UgenOp::Mul(p_plus, frac_pi_4), span)?;
                    let gl = self.push(Rate::Control, UgenOp::Cos(angle), span)?;
                    let gr = self.push(Rate::Control, UgenOp::Sin(angle), span)?;
                    let l = self.push(rate, UgenOp::Mul(scaled, gl), span)?;
                    let r = self.push(rate, UgenOp::Mul(scaled, gr), span)?;
                    Ok(Signal::Multi(vec![l, r]))
                }
            }
            "Warp1" => {
                let num_ch = self
                    .const_arg_num(args, 0, "numChannels", 1.0)
                    .clamp(1.0, 2.0) as usize;
                let bufnum = self.arg_or_const(args, 1, "bufnum", 0.0, span)?;
                let pointer = self.arg_or_const(args, 2, "pointer", 0.0, span)?;
                let freq_scale = self.arg_or_const(args, 3, "freqScale", 1.0, span)?;
                let win_size = self.arg_or_const(args, 4, "windowSize", 0.2, span)?;
                let overlaps = self.arg_or_const(args, 6, "overlaps", 8.0, span)?;
                self.with_mul_add(args, 9, span, |b| {
                    let min_win = b.push_const(0.02, span)?;
                    let safe_win =
                        b.push(Rate::Control, UgenOp::Max(win_size.first(), min_win), span)?;
                    let trig_freq =
                        b.push(Rate::Control, UgenOp::Div(overlaps.first(), safe_win), span)?;
                    let zero = b.push_const(0.0, span)?;
                    let trig = b.push(
                        rate,
                        UgenOp::Impulse {
                            freq: trig_freq,
                            phase: zero,
                        },
                        span,
                    )?;
                    let raw = b.push(
                        rate,
                        UgenOp::GrainBuf {
                            trig,
                            dur: safe_win,
                            bufnum: bufnum.first(),
                            rate: freq_scale.first(),
                            pos: pointer.first(),
                        },
                        span,
                    )?;
                    Ok(if num_ch == 2 {
                        Signal::Multi(vec![raw, raw])
                    } else {
                        Signal::Mono(raw)
                    })
                })
            }
            "SoundIn" | "AudioIn" => {
                let bus = self.arg_or_const(args, 0, "bus", 0.0, span)?;
                self.with_mul_add(args, 1, span, |b| {
                    let z = b.push_const(0.0, span)?;
                    let n = bus.channels().len().max(1);
                    Ok(if n == 1 {
                        Signal::Mono(z)
                    } else {
                        Signal::Multi(vec![z; n])
                    })
                })
            }

            // --- Noise & Chaos ---
            "WhiteNoise" | "PinkNoise" | "BrownNoise" | "GrayNoise" | "ClipNoise" => {
                let op = match class {
                    "WhiteNoise" => UgenOp::WhiteNoise,
                    "PinkNoise" => UgenOp::PinkNoise,
                    "BrownNoise" => UgenOp::BrownNoise,
                    "GrayNoise" => UgenOp::GrayNoise,
                    _ => UgenOp::ClipNoise,
                };
                self.with_mul_add(args, 0, span, |b| Ok(Signal::Mono(b.push(rate, op, span)?)))
            }
            "Dust" | "Dust2" => {
                let density = self.arg_or_const(args, 0, "density", 1.0, span)?;
                let is_bipolar = class == "Dust2";
                self.with_mul_add(args, 1, span, |b| {
                    b.map_unary_at(&density, rate, span, |d| {
                        if is_bipolar {
                            UgenOp::Dust2 { density: d }
                        } else {
                            UgenOp::Dust { density: d }
                        }
                    })
                })
            }
            "TRand" | "TExpRand" | "TIRand" => {
                let default_lo = if class == "TExpRand" { 0.01 } else { 0.0 };
                let lo = self.arg_or_const(args, 0, "lo", default_lo, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let trig = self.arg_or_const(args, 2, "trig", 0.0, span)?;
                let exp = class == "TExpRand";
                let integer = class == "TIRand";
                let lo_id = lo.first();
                let hi_id = hi.first();
                self.map_unary_at(&trig, rate, span, |t| UgenOp::TRand {
                    lo: lo_id,
                    hi: hi_id,
                    trig: t,
                    exp,
                    integer,
                })
            }
            "LFNoise0" | "LFDNoise0" | "LFNoise1" | "LFDNoise1" | "LFNoise2" | "LFDNoise3"
            | "LFClipNoise" | "LFDClipNoise" => {
                let freq = self.arg_or_const(args, 0, "freq", 5.0, span)?;
                self.with_mul_add(args, 1, span, |b| {
                    b.map_unary_at(&freq, rate, span, |f| match class {
                        "LFNoise0" | "LFDNoise0" => UgenOp::LfNoise0 { freq: f },
                        "LFNoise1" | "LFDNoise1" => UgenOp::LfNoise1 { freq: f },
                        "LFNoise2" | "LFDNoise3" => UgenOp::LfNoise2 { freq: f },
                        _ => UgenOp::LfClipNoise { freq: f },
                    })
                })
            }
            "Crackle" => {
                let chaos = self.arg_or_const(args, 0, "chaosParam", 1.5, span)?;
                self.with_mul_add(args, 1, span, |b| {
                    b.map_unary_at(&chaos, rate, span, |c| UgenOp::Crackle { param: c })
                })
            }

            // --- Filters & Dynamics ---
            "LPF" | "HPF" => {
                let is_hp = class == "HPF";
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq =
                    self.arg_or_const(args, 1, "freq", if is_hp { 440.0 } else { 1000.0 }, span)?;
                self.with_mul_add(args, 2, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| {
                        if is_hp {
                            UgenOp::Hpf { input: i, freq: f }
                        } else {
                            UgenOp::Lpf { input: i, freq: f }
                        }
                    })
                })
            }
            "RLPF" | "BLowPass" | "BLowPass4" | "RHPF" | "BHiPass" | "BHiPass4" => {
                let is_hp = matches!(class, "RHPF" | "BHiPass" | "BHiPass4");
                let is_4 = matches!(class, "BLowPass4" | "BHiPass4");
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let def_freq = if is_4 {
                    1200.0
                } else if is_hp {
                    440.0
                } else {
                    1000.0
                };
                let freq = self.arg_or_const(args, 1, "freq", def_freq, span)?;
                let rq = self.arg_or_const(args, 2, "rq", if is_4 { 1.0 } else { 0.5 }, span)?;
                self.with_mul_add(args, 3, span, |b| {
                    let rq_id = rq.first();
                    let make = |i, f| {
                        if is_hp {
                            UgenOp::Rhpf {
                                input: i,
                                freq: f,
                                rq: rq_id,
                            }
                        } else {
                            UgenOp::Rlpf {
                                input: i,
                                freq: f,
                                rq: rq_id,
                            }
                        }
                    };
                    let mut sig = b.map_binary_at(&input, &freq, rate, span, make)?;
                    if is_4 {
                        sig = b.map_binary_at(&sig, &freq, rate, span, make)?;
                    }
                    Ok(sig)
                })
            }
            "BPF" | "BBandPass" | "BRF" | "BBandStop" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let is_bw = matches!(class, "BBandPass" | "BBandStop");
                let is_stop = matches!(class, "BRF" | "BBandStop");
                let rq = self.resolve_bp_rq(is_bw, args, span)?;
                self.with_mul_add(args, 3, span, |b| {
                    let rq_id = rq.first();
                    b.map_binary_at(&input, &freq, rate, span, |i, f| {
                        if is_stop {
                            UgenOp::Brf {
                                input: i,
                                freq: f,
                                rq: rq_id,
                            }
                        } else {
                            UgenOp::Bpf {
                                input: i,
                                freq: f,
                                rq: rq_id,
                            }
                        }
                    })
                })
            }
            "BPeakEQ" | "MidEQ" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                let db = self.arg_or_const(args, 3, "db", 0.0, span)?;
                self.with_mul_add(args, 4, span, |b| {
                    let rq_id = rq.first();
                    let db_id = db.first();
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::BPeakEq {
                        input: i,
                        freq: f,
                        rq: rq_id,
                        db: db_id,
                    })
                })
            }
            "BAllPass" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                self.with_mul_add(args, 3, span, |b| {
                    let rq_id = rq.first();
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::BAllPass {
                        input: i,
                        freq: f,
                        rq: rq_id,
                    })
                })
            }
            "HPZ1" | "LPZ1" | "HPZ2" | "LPZ2" | "BPZ2" | "BRZ2" | "Delay1" | "Delay2"
            | "Hasher" | "Slope" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let op: fn(usize) -> UgenOp = match class {
                    "HPZ1" => UgenOp::Hpz1,
                    "LPZ1" => UgenOp::Lpz1,
                    "HPZ2" => UgenOp::Hpz2,
                    "LPZ2" => UgenOp::Lpz2,
                    "BPZ2" => UgenOp::Bpz2,
                    "BRZ2" => UgenOp::Brz2,
                    "Delay1" => UgenOp::Delay1,
                    "Delay2" => UgenOp::Delay2,
                    "Hasher" => UgenOp::Hasher,
                    _ => UgenOp::Slope,
                };
                self.with_mul_add(args, 1, span, |b| b.map_unary_at(&input, rate, span, op))
            }
            "MantissaMask" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let bits = self.arg_or_const(args, 1, "bits", 3.0, span)?.first();
                self.with_mul_add(args, 2, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::MantissaMask {
                        input: i,
                        bits,
                    })
                })
            }
            "Integrator" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 1.0, span)?.first();
                self.with_mul_add(args, 2, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::Integrator {
                        input: i,
                        coef,
                    })
                })
            }
            "Normalizer" | "Limiter" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let level = self.arg_or_const(args, 1, "level", 1.0, span)?.first();
                let dur = self.arg_or_const(args, 2, "dur", 0.01, span)?.first();
                let normalize = class == "Normalizer";
                self.map_unary_at(&input, rate, span, |i| UgenOp::Limiter {
                    input: i,
                    level,
                    dur,
                    normalize,
                })
            }
            "PitchShift" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let window_size = self.arg_or_const(args, 1, "windowSize", 0.2, span)?.first();
                let pitch_ratio = self.arg_or_const(args, 2, "pitchRatio", 1.0, span)?.first();
                self.with_mul_add(args, 5, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::PitchShift {
                        input: i,
                        window_size,
                        pitch_ratio,
                    })
                })
            }
            "BLowShelf" | "BHiShelf" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rs = self.arg_or_const(args, 2, "rs", 1.0, span)?.first();
                let db = self.arg_or_const(args, 3, "db", 0.0, span)?.first();
                let is_hi = class == "BHiShelf";
                self.with_mul_add(args, 4, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| {
                        if is_hi {
                            UgenOp::BHiShelf {
                                input: i,
                                freq: f,
                                rs,
                                db,
                            }
                        } else {
                            UgenOp::BLowShelf {
                                input: i,
                                freq: f,
                                rs,
                                db,
                            }
                        }
                    })
                })
            }
            "Resonz" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let bwr = self.arg_or_const(args, 2, "bwr", 1.0, span)?.first();
                self.with_mul_add(args, 3, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Resonz {
                        input: i,
                        freq: f,
                        bwr,
                    })
                })
            }
            "Ringz" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let decay = self.arg_or_const(args, 2, "decaytime", 1.0, span)?.first();
                self.with_mul_add(args, 3, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Ringz {
                        input: i,
                        freq: f,
                        decay,
                    })
                })
            }
            "Formlet" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let attack = self
                    .arg_or_const(args, 2, "attacktime", 0.01, span)?
                    .first();
                let decay = self.arg_or_const(args, 3, "decaytime", 0.1, span)?.first();
                self.with_mul_add(args, 4, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Formlet {
                        input: i,
                        freq: f,
                        attack,
                        decay,
                    })
                })
            }
            "MoogFF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let gain = self.arg_or_const(args, 2, "gain", 2.0, span)?.first();
                self.with_mul_add(args, 4, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::MoogFF {
                        input: i,
                        freq: f,
                        gain,
                    })
                })
            }
            "MoogLadder" | "MoogVCF" | "RLPFD" => {
                let freq_name = if class == "MoogVCF" { "fco" } else { "ffreq" };
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, freq_name, 440.0, span)?;
                let res = self.arg_or_const(args, 2, "res", 0.0, span)?;
                let mul_pos = if class == "RLPFD" { 4 } else { 3 };
                self.with_mul_add(args, mul_pos, span, |b| {
                    let scale = b.push_const(3.8, span)?;
                    let gain = b.push(Rate::Control, UgenOp::Mul(res.first(), scale), span)?;
                    b.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::MoogFF {
                        input: i,
                        freq: f,
                        gain,
                    })
                })
            }
            "OnePole" | "OneZero" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 0.5, span)?;
                let is_zero = class == "OneZero";
                self.with_mul_add(args, 2, span, |b| {
                    b.map_binary_at(&input, &coef, rate, span, |i, c| {
                        if is_zero {
                            UgenOp::OneZero { input: i, coef: c }
                        } else {
                            UgenOp::OnePole { input: i, coef: c }
                        }
                    })
                })
            }
            "TwoZero" | "TwoPole" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let radius = self.arg_or_const(args, 2, "radius", 0.8, span)?.first();
                let is_pole = class == "TwoPole";
                self.with_mul_add(args, 3, span, |b| {
                    b.map_binary_at(&input, &freq, rate, span, |i, f| {
                        if is_pole {
                            UgenOp::TwoPole {
                                input: i,
                                freq: f,
                                radius,
                            }
                        } else {
                            UgenOp::TwoZero {
                                input: i,
                                freq: f,
                                radius,
                            }
                        }
                    })
                })
            }
            "FOS" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let a0 = self.arg_or_const(args, 1, "a0", 0.0, span)?.first();
                let a1 = self.arg_or_const(args, 2, "a1", 0.0, span)?.first();
                let b1 = self.arg_or_const(args, 3, "b1", 0.0, span)?.first();
                self.with_mul_add(args, 4, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::Fos {
                        input: i,
                        a0,
                        a1,
                        b1,
                    })
                })
            }
            "SOS" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let a0 = self.arg_or_const(args, 1, "a0", 0.0, span)?.first();
                let a1 = self.arg_or_const(args, 2, "a1", 0.0, span)?.first();
                let a2 = self.arg_or_const(args, 3, "a2", 0.0, span)?.first();
                let b1 = self.arg_or_const(args, 4, "b1", 0.0, span)?.first();
                let b2 = self.arg_or_const(args, 5, "b2", 0.0, span)?.first();
                self.with_mul_add(args, 6, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::Sos {
                        input: i,
                        a0,
                        a1,
                        a2,
                        b1,
                        b2,
                    })
                })
            }
            "Median" => {
                let length = clamp_count(self.const_arg_num(args, 0, "length", 3.0), 3, 5, 3) as u8;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                self.with_mul_add(args, 2, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::Median { input: i, length })
                })
            }
            "Spring" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let spring = self.arg_or_const(args, 1, "spring", 1.0, span)?.first();
                let damp = self.arg_or_const(args, 2, "damp", 0.0, span)?.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Spring {
                    input: i,
                    spring,
                    damp,
                })
            }
            "TBall" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let gravity = self.arg_or_const(args, 1, "g", 10.0, span)?.first();
                let damp = self.arg_or_const(args, 2, "damp", 0.0, span)?.first();
                let friction = self.arg_or_const(args, 3, "friction", 0.01, span)?.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::TBall {
                    input: i,
                    gravity,
                    damp,
                    friction,
                })
            }
            "LeakDC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 0.995, span)?;
                self.with_mul_add(args, 2, span, |b| {
                    b.map_binary_at(&input, &coef, rate, span, |i, c| UgenOp::LeakDc {
                        input: i,
                        coef: c,
                    })
                })
            }
            "Compander" | "CompanderD" => {
                let is_self = class == "CompanderD";
                let off = usize::from(!is_self);
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let ctrl = if is_self {
                    None
                } else {
                    Some(self.arg_or_const(args, 1, "control", 0.0, span)?.first())
                };
                let thresh = self
                    .arg_or_const(args, off + 1, "thresh", 0.5, span)?
                    .first();
                let slope_below = self
                    .arg_or_const(args, off + 2, "slopeBelow", 1.0, span)?
                    .first();
                let slope_above = self
                    .arg_or_const(args, off + 3, "slopeAbove", 0.5, span)?
                    .first();
                let clamp_time = self
                    .arg_or_const(args, off + 4, "clampTime", 0.01, span)?
                    .first();
                let relax_time = self
                    .arg_or_const(args, off + 5, "relaxTime", 0.1, span)?
                    .first();
                self.with_mul_add(args, off + 6, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::Compander {
                        input: i,
                        control: ctrl.unwrap_or(i),
                        thresh,
                        slope_below,
                        slope_above,
                        clamp_time,
                        relax_time,
                    })
                })
            }

            // --- Delays, Combs, Allpass, Reverbs, Smoothers ---
            "DelayN" | "DelayL" | "DelayC" | "BufDelayN" | "BufDelayL" | "BufDelayC" => {
                let (input, maxdelay) = if class.starts_with("Buf") {
                    let _buf = self.arg_or_const(args, 0, "buf", 0.0, span)?;
                    (self.arg_or_const(args, 1, "in", 0.0, span)?, 2.0)
                } else {
                    (
                        self.arg_or_const(args, 0, "in", 0.0, span)?,
                        self.const_arg_num(args, 1, "maxdelaytime", 0.2),
                    )
                };
                let delay_time = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                self.with_mul_add(args, 3, span, |b| {
                    b.map_binary_at(&input, &delay_time, rate, span, |i, t| UgenOp::Delay {
                        input: i,
                        maxdelay,
                        time: t,
                    })
                })
            }
            "BufCombN" | "BufCombL" | "BufCombC" | "BufAllpassN" | "BufAllpassL"
            | "BufAllpassC" | "CombN" | "CombL" | "CombC" | "AllpassN" | "AllpassL"
            | "AllpassC" => {
                let is_allpass = class.contains("Allpass");
                let (input, maxdelay) = if class.starts_with("Buf") {
                    let _buf = self.arg_or_const(args, 0, "buf", 0.0, span)?;
                    (self.arg_or_const(args, 1, "in", 0.0, span)?, 2.0)
                } else {
                    (
                        self.arg_or_const(args, 0, "in", 0.0, span)?,
                        self.const_arg_num(args, 1, "maxdelaytime", 0.2),
                    )
                };
                let delay = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let decay = self.arg_or_const(args, 3, "decaytime", 1.0, span)?.first();
                self.with_mul_add(args, 4, span, |b| {
                    b.map_binary_at(&input, &delay, rate, span, |i, d| {
                        if is_allpass {
                            UgenOp::Allpass {
                                input: i,
                                maxdelay,
                                delay: d,
                                decay,
                            }
                        } else {
                            UgenOp::Comb {
                                input: i,
                                maxdelay,
                                delay: d,
                                decay,
                            }
                        }
                    })
                })
            }
            "FreeVerb" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mix = self.arg_or_const(args, 1, "mix", 0.33, span)?.first();
                let room = self.arg_or_const(args, 2, "room", 0.5, span)?.first();
                let damp = self.arg_or_const(args, 3, "damp", 0.5, span)?.first();
                self.with_mul_add(args, 4, span, |b| {
                    b.map_unary_at(&input, rate, span, |i| UgenOp::FreeVerb {
                        input: i,
                        mix,
                        room,
                        damp,
                    })
                })
            }
            _ => self.eval_ugen_ctor_ext(class, rate, args, span),
        }
    }
}
