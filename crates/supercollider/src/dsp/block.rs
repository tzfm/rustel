use super::state::NodeState;
use super::*;

impl DspGraph {
    /// Render a contiguous block of `len <= CONTROL_BLOCK_SIZE` stereo samples into
    /// `out_l[..len]` and `out_r[..len]` (accumulating), interpolating `.kr` to `.ar`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_block_chunk(
        &mut self,
        len: usize,
        freq_hz: f64,
        gate: f64,
        voice_gain: f64,
        buffers: &mut [ScBuffer],
        bufs: &mut [[f64; CONTROL_BLOCK_SIZE]],
        out_l: &mut [f64],
        out_r: &mut [f64],
    ) {
        let len = len.min(CONTROL_BLOCK_SIZE);
        if len == 0 {
            return;
        }
        let eff_freq = self.freq_override.unwrap_or(freq_hz);
        let eff_gate = self.gate_override.unwrap_or(gate);
        let sr = self.sample_rate;
        let inv_sr = 1.0 / sr;
        let kr_dt = (len as f64) * inv_sr;
        let kr_sr = sr / (len as f64);
        let first_chunk = !self.scalar_initialized;
        let mut dummy_buses = BusMatrix::default();
        let mut dummy_bus_flag = false;

        // 1. Scalar (`ir`) pass: full init on first chunk, refresh dynamic params each chunk.
        if first_chunk {
            for i in 0..self.ir_nodes.len() {
                let idx = self.ir_nodes[i];
                self.eval_node_scalar(
                    idx,
                    eff_freq,
                    eff_gate,
                    voice_gain,
                    [0.0, 0.0],
                    &mut dummy_buses,
                    buffers,
                    sr,
                    inv_sr,
                    sr,
                    &mut dummy_bus_flag,
                );
            }
        } else {
            for i in 0..self.dynamic_scalar_nodes.len() {
                let idx = self.dynamic_scalar_nodes[i];
                let val = match &self.graph.nodes[idx].op {
                    UgenOp::Freq => eff_freq,
                    UgenOp::Gate => eff_gate,
                    UgenOp::Param { default, .. } => self.param_map[idx]
                        .and_then(|slot| self.param_values.get(slot).copied())
                        .unwrap_or(*default),
                    _ => self.values[idx],
                };
                self.values[idx] = sanitize_value(val);
            }
        }
        for &idx in &self.ir_nodes {
            if self.needs_buf[idx] {
                bufs[idx][..len].fill(self.values[idx]);
            }
        }

        // 2. Control-rate (`kr`) pass with smooth linear interpolation into `bufs[idx]` for `.ar` consumers.
        let inv_len = 1.0 / (len as f64);
        for i in 0..self.kr_nodes.len() {
            let idx = self.kr_nodes[i];
            let prev = if first_chunk {
                match &self.graph.nodes[idx].op {
                    UgenOp::EnvGen { shape, .. } => env_start_level(shape, &self.values),
                    UgenOp::Line { start, .. } => self.values[*start],
                    _ => f64::NAN,
                }
            } else {
                self.prev_values[idx]
            };
            self.eval_node_scalar(
                idx,
                eff_freq,
                eff_gate,
                voice_gain,
                [0.0, 0.0],
                &mut dummy_buses,
                buffers,
                sr,
                kr_dt,
                kr_sr,
                &mut dummy_bus_flag,
            );
            let cur = self.values[idx];
            self.prev_values[idx] = cur;
            if self.needs_buf[idx] {
                let start_val = if prev.is_nan() { cur } else { prev };
                let dst = &mut bufs[idx][..len];
                if (cur - start_val).abs() < 1e-15 {
                    dst.fill(cur);
                } else {
                    let step = (cur - start_val) * inv_len;
                    for (k, slot) in dst.iter_mut().enumerate() {
                        *slot = start_val + step * ((k + 1) as f64);
                    }
                }
            }
        }

        self.scalar_initialized = true;

        // 3. Audio-rate (`ar`) pass: tight per-node `0..len` inner loops writing directly into `bufs[idx]`.
        for i in 0..self.ar_nodes.len() {
            let idx = self.ar_nodes[i];
            let (prev_bufs, rest_bufs) = bufs.split_at_mut(idx);
            let out = &mut rest_bufs[0][..len];
            match &self.graph.nodes[idx].op {
                UgenOp::Const(v) => out.fill(*v),
                UgenOp::Freq => out.fill(eff_freq),
                UgenOp::Gate => out.fill(eff_gate),
                UgenOp::Param { default, .. } => {
                    let v = self.param_map[idx]
                        .and_then(|slot| self.param_values.get(slot).copied())
                        .unwrap_or(*default);
                    out.fill(v);
                }
                UgenOp::Add(a, b) => {
                    let a_sc = self.graph.nodes[*a].rate == Rate::Scalar;
                    let b_sc = self.graph.nodes[*b].rate == Rate::Scalar;
                    if b_sc && !a_sc {
                        let ba = &prev_bufs[*a][..len];
                        let sb = self.values[*b];
                        for k in 0..len {
                            out[k] = ba[k] + sb;
                        }
                    } else if a_sc && !b_sc {
                        let sa = self.values[*a];
                        let bb = &prev_bufs[*b][..len];
                        for k in 0..len {
                            out[k] = sa + bb[k];
                        }
                    } else if a_sc && b_sc {
                        out.fill(self.values[*a] + self.values[*b]);
                    } else {
                        let ba = &prev_bufs[*a][..len];
                        let bb = &prev_bufs[*b][..len];
                        for k in 0..len {
                            out[k] = ba[k] + bb[k];
                        }
                    }
                }
                UgenOp::Sub(a, b) => {
                    let a_sc = self.graph.nodes[*a].rate == Rate::Scalar;
                    let b_sc = self.graph.nodes[*b].rate == Rate::Scalar;
                    if b_sc && !a_sc {
                        let ba = &prev_bufs[*a][..len];
                        let sb = self.values[*b];
                        for k in 0..len {
                            out[k] = ba[k] - sb;
                        }
                    } else if a_sc && !b_sc {
                        let sa = self.values[*a];
                        let bb = &prev_bufs[*b][..len];
                        for k in 0..len {
                            out[k] = sa - bb[k];
                        }
                    } else if a_sc && b_sc {
                        out.fill(self.values[*a] - self.values[*b]);
                    } else {
                        let ba = &prev_bufs[*a][..len];
                        let bb = &prev_bufs[*b][..len];
                        for k in 0..len {
                            out[k] = ba[k] - bb[k];
                        }
                    }
                }
                UgenOp::Mul(a, b) => {
                    let a_sc = self.graph.nodes[*a].rate == Rate::Scalar;
                    let b_sc = self.graph.nodes[*b].rate == Rate::Scalar;
                    if b_sc && !a_sc {
                        let ba = &prev_bufs[*a][..len];
                        let sb = self.values[*b];
                        for k in 0..len {
                            out[k] = ba[k] * sb;
                        }
                    } else if a_sc && !b_sc {
                        let sa = self.values[*a];
                        let bb = &prev_bufs[*b][..len];
                        for k in 0..len {
                            out[k] = sa * bb[k];
                        }
                    } else if a_sc && b_sc {
                        out.fill(self.values[*a] * self.values[*b]);
                    } else {
                        let ba = &prev_bufs[*a][..len];
                        let bb = &prev_bufs[*b][..len];
                        for k in 0..len {
                            out[k] = ba[k] * bb[k];
                        }
                    }
                }
                UgenOp::Div(a, b) => {
                    let ba = &prev_bufs[*a][..len];
                    let bb = &prev_bufs[*b][..len];
                    for k in 0..len {
                        let d = bb[k];
                        out[k] = if d.abs() < 1e-12 { 0.0 } else { ba[k] / d };
                    }
                }
                UgenOp::Min(a, b) => {
                    let ba = &prev_bufs[*a][..len];
                    let bb = &prev_bufs[*b][..len];
                    for k in 0..len {
                        out[k] = ba[k].min(bb[k]);
                    }
                }
                UgenOp::Max(a, b) => {
                    let ba = &prev_bufs[*a][..len];
                    let bb = &prev_bufs[*b][..len];
                    for k in 0..len {
                        out[k] = ba[k].max(bb[k]);
                    }
                }
                UgenOp::Neg(a) => {
                    let ba = &prev_bufs[*a][..len];
                    for k in 0..len {
                        out[k] = -ba[k];
                    }
                }
                UgenOp::Abs(a) => {
                    let ba = &prev_bufs[*a][..len];
                    for k in 0..len {
                        out[k] = ba[k].abs();
                    }
                }
                UgenOp::Tanh(a) => {
                    let ba = &prev_bufs[*a][..len];
                    for k in 0..len {
                        out[k] = ba[k].tanh();
                    }
                }
                UgenOp::SoftClip(a) => {
                    let ba = &prev_bufs[*a][..len];
                    for k in 0..len {
                        let x = ba[k];
                        let ax = x.abs();
                        out[k] = if ax <= 0.5 { x } else { (ax - 0.25) / x };
                    }
                }
                UgenOp::Distort(a) => {
                    let ba = &prev_bufs[*a][..len];
                    for k in 0..len {
                        let x = ba[k];
                        out[k] = x / (1.0 + x.abs());
                    }
                }
                UgenOp::SinOsc { freq, phase } => {
                    let bf = &prev_bufs[*freq][..len];
                    let bp = &prev_bufs[*phase][..len];
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    let tau_dt = TAU * inv_sr;
                    for k in 0..len {
                        out[k] = fast_sin(ph + bp[k]);
                        ph = wrap_tau(ph + bf[k] * tau_dt);
                    }
                    st.phase = ph;
                }
                UgenOp::SinOscFB { freq, feedback } => {
                    let bf = &prev_bufs[*freq][..len];
                    let bfb = &prev_bufs[*feedback][..len];
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    let mut z1 = st.z1;
                    let tau_dt = TAU * inv_sr;
                    for k in 0..len {
                        let y = fast_sin(ph + bfb[k].clamp(-4.0, 4.0) * z1);
                        z1 = y;
                        out[k] = y;
                        ph = wrap_tau(ph + bf[k] * tau_dt);
                    }
                    st.phase = ph;
                    st.z1 = z1;
                }
                UgenOp::Saw { freq } => {
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    if self.graph.nodes[*freq].rate == Rate::Scalar {
                        let inc = (self.values[*freq] * inv_sr).clamp(-0.49, 0.49);
                        let abs_inc = inc.abs();
                        for slot in out.iter_mut() {
                            *slot = (ph - 0.5) - 0.5 * poly_blep(ph, abs_inc);
                            ph = wrap_01(ph + inc);
                        }
                    } else {
                        let bf = &prev_bufs[*freq][..len];
                        for k in 0..len {
                            let inc = (bf[k] * inv_sr).clamp(-0.49, 0.49);
                            out[k] = (ph - 0.5) - 0.5 * poly_blep(ph, inc.abs());
                            ph = wrap_01(ph + inc);
                        }
                    }
                    st.phase = ph;
                }
                UgenOp::LfSaw { freq } => {
                    let bf = &prev_bufs[*freq][..len];
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    for k in 0..len {
                        out[k] = 2.0 * ph - 1.0;
                        ph = wrap_01(ph + bf[k] * inv_sr);
                    }
                    st.phase = ph;
                }
                UgenOp::Pulse { freq, width } => {
                    let bf = &prev_bufs[*freq][..len];
                    let bw = &prev_bufs[*width][..len];
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    for k in 0..len {
                        let w = bw[k].clamp(0.01, 0.99);
                        let inc = (bf[k] * inv_sr).clamp(-0.49, 0.49);
                        let abs_inc = inc.abs();
                        let raw = if ph < w { 1.0 - w } else { -w };
                        let pw = if ph >= w { ph - w } else { ph - w + 1.0 };
                        out[k] = raw + 0.5 * poly_blep(ph, abs_inc) - 0.5 * poly_blep(pw, abs_inc);
                        ph = wrap_01(ph + inc);
                    }
                    st.phase = ph;
                }
                UgenOp::LfPulse { freq, width } => {
                    let bf = &prev_bufs[*freq][..len];
                    let bw = &prev_bufs[*width][..len];
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    for k in 0..len {
                        let w = bw[k].clamp(0.01, 0.99);
                        out[k] = if ph < w { 1.0 } else { 0.0 };
                        ph = wrap_01(ph + bf[k] * inv_sr);
                    }
                    st.phase = ph;
                }
                UgenOp::LfTri { freq } => {
                    let bf = &prev_bufs[*freq][..len];
                    let st = &mut self.states[idx];
                    let mut ph = st.phase;
                    for k in 0..len {
                        out[k] = if ph < 0.25 {
                            4.0 * ph
                        } else if ph < 0.75 {
                            2.0 - 4.0 * ph
                        } else {
                            4.0 * ph - 4.0
                        };
                        ph = wrap_01(ph + bf[k] * inv_sr);
                    }
                    st.phase = ph;
                }
                UgenOp::WhiteNoise => {
                    let st = &mut self.states[idx];
                    for slot in out.iter_mut() {
                        *slot = st.next_rand_bipolar();
                    }
                }
                UgenOp::PinkNoise => {
                    let st = &mut self.states[idx];
                    let (mut z1, mut z2, mut z3) = (st.z1, st.z2, st.z3);
                    for slot in out.iter_mut() {
                        let w = st.next_rand_bipolar();
                        z1 = 0.997 * z1 + w * 0.029;
                        z2 = 0.985 * z2 + w * 0.032;
                        z3 = 0.950 * z3 + w * 0.048;
                        *slot = ((z1 + z2 + z3 + w * 0.18) * 0.5).clamp(-1.0, 1.0);
                    }
                    st.z1 = z1;
                    st.z2 = z2;
                    st.z3 = z3;
                }
                UgenOp::Lpf { input, freq } => {
                    let bx = &prev_bufs[*input][..len];
                    let st = &mut self.states[idx];
                    let max_f = sr * 0.45;
                    if self.graph.nodes[*freq].rate == Rate::Scalar {
                        biquad_update_coeffs(
                            st,
                            self.values[*freq].clamp(10.0, max_f),
                            FRAC_1_SQRT_2,
                            0.0,
                            sr,
                            BiquadMode::Lowpass,
                        );
                        biquad_block_const(st, bx, out);
                    } else {
                        let bf = &prev_bufs[*freq][..len];
                        for k in 0..len {
                            out[k] = biquad_tick(
                                st,
                                bx[k],
                                bf[k].clamp(10.0, max_f),
                                FRAC_1_SQRT_2,
                                0.0,
                                sr,
                                BiquadMode::Lowpass,
                            );
                        }
                    }
                }
                UgenOp::Hpf { input, freq } => {
                    let bx = &prev_bufs[*input][..len];
                    let st = &mut self.states[idx];
                    let max_f = sr * 0.45;
                    if self.graph.nodes[*freq].rate == Rate::Scalar {
                        biquad_update_coeffs(
                            st,
                            self.values[*freq].clamp(10.0, max_f),
                            FRAC_1_SQRT_2,
                            0.0,
                            sr,
                            BiquadMode::Highpass,
                        );
                        biquad_block_const(st, bx, out);
                    } else {
                        let bf = &prev_bufs[*freq][..len];
                        for k in 0..len {
                            out[k] = biquad_tick(
                                st,
                                bx[k],
                                bf[k].clamp(10.0, max_f),
                                FRAC_1_SQRT_2,
                                0.0,
                                sr,
                                BiquadMode::Highpass,
                            );
                        }
                    }
                }
                UgenOp::Rlpf { input, freq, rq } => {
                    let bx = &prev_bufs[*input][..len];
                    let st = &mut self.states[idx];
                    let max_f = sr * 0.45;
                    let f_sc = self.graph.nodes[*freq].rate == Rate::Scalar;
                    let rq_sc = self.graph.nodes[*rq].rate == Rate::Scalar;
                    if f_sc && rq_sc {
                        let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                        biquad_update_coeffs(
                            st,
                            self.values[*freq].clamp(10.0, max_f),
                            q,
                            0.0,
                            sr,
                            BiquadMode::Lowpass,
                        );
                        biquad_block_const(st, bx, out);
                    } else {
                        for k in 0..len {
                            let fv = if f_sc {
                                self.values[*freq]
                            } else {
                                prev_bufs[*freq][k]
                            };
                            let rqv = if rq_sc {
                                self.values[*rq]
                            } else {
                                prev_bufs[*rq][k]
                            };
                            let q = (1.0 / rqv.clamp(0.02, 4.0)).clamp(0.25, 50.0);
                            out[k] = biquad_tick(
                                st,
                                bx[k],
                                fv.clamp(10.0, max_f),
                                q,
                                0.0,
                                sr,
                                BiquadMode::Lowpass,
                            );
                        }
                    }
                }
                UgenOp::Rhpf { input, freq, rq } => {
                    let bx = &prev_bufs[*input][..len];
                    let st = &mut self.states[idx];
                    let max_f = sr * 0.45;
                    let f_sc = self.graph.nodes[*freq].rate == Rate::Scalar;
                    let rq_sc = self.graph.nodes[*rq].rate == Rate::Scalar;
                    if f_sc && rq_sc {
                        let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                        biquad_update_coeffs(
                            st,
                            self.values[*freq].clamp(10.0, max_f),
                            q,
                            0.0,
                            sr,
                            BiquadMode::Highpass,
                        );
                        biquad_block_const(st, bx, out);
                    } else {
                        for k in 0..len {
                            let fv = if f_sc {
                                self.values[*freq]
                            } else {
                                prev_bufs[*freq][k]
                            };
                            let rqv = if rq_sc {
                                self.values[*rq]
                            } else {
                                prev_bufs[*rq][k]
                            };
                            let q = (1.0 / rqv.clamp(0.02, 4.0)).clamp(0.25, 50.0);
                            out[k] = biquad_tick(
                                st,
                                bx[k],
                                fv.clamp(10.0, max_f),
                                q,
                                0.0,
                                sr,
                                BiquadMode::Highpass,
                            );
                        }
                    }
                }
                UgenOp::Bpf { input, freq, rq } => {
                    let bx = &prev_bufs[*input][..len];
                    let st = &mut self.states[idx];
                    let max_f = sr * 0.45;
                    let f_sc = self.graph.nodes[*freq].rate == Rate::Scalar;
                    let rq_sc = self.graph.nodes[*rq].rate == Rate::Scalar;
                    if f_sc && rq_sc {
                        let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                        biquad_update_coeffs(
                            st,
                            self.values[*freq].clamp(10.0, max_f),
                            q,
                            0.0,
                            sr,
                            BiquadMode::Bandpass,
                        );
                        biquad_block_const(st, bx, out);
                    } else {
                        for k in 0..len {
                            let fv = if f_sc {
                                self.values[*freq]
                            } else {
                                prev_bufs[*freq][k]
                            };
                            let rqv = if rq_sc {
                                self.values[*rq]
                            } else {
                                prev_bufs[*rq][k]
                            };
                            let q = (1.0 / rqv.clamp(0.02, 4.0)).clamp(0.25, 50.0);
                            out[k] = biquad_tick(
                                st,
                                bx[k],
                                fv.clamp(10.0, max_f),
                                q,
                                0.0,
                                sr,
                                BiquadMode::Bandpass,
                            );
                        }
                    }
                }
                UgenOp::MoogFF { input, freq, gain } => {
                    let bx = &prev_bufs[*input][..len];
                    let bf = &prev_bufs[*freq][..len];
                    let bg = &prev_bufs[*gain][..len];
                    let st = &mut self.states[idx];
                    let max_f = sr * 0.45;
                    let (mut z1, mut z2, mut z3, mut z4) = (st.z1, st.z2, st.z3, st.z4);
                    for k in 0..len {
                        let fc = bf[k].clamp(20.0, max_f);
                        if fc != st.bq_freq {
                            let g = (PI * fc / sr).tan();
                            let inv = 1.0 / (1.0 + g);
                            let b0 = g * inv;
                            let a1 = (g - 1.0) * inv;
                            let b0_2 = b0 * b0;
                            st.bq_freq = fc;
                            st.bq_b0 = b0;
                            st.bq_a1 = a1;
                            st.bq_b2 = b0_2 * b0_2;
                        }
                        let b0 = st.bq_b0;
                        let a1 = st.bq_a1;
                        let b0_4 = st.bq_b2;
                        let kk = bg[k].clamp(0.0, 4.0);
                        let x = bx[k];
                        let past = b0 * (b0 * (b0 * z1 + z2) + z3) + z4;
                        let y4 = (b0_4 * x + past) / (1.0 + kk * b0_4);
                        let u = x - kk * y4;
                        let y1 = b0 * u + z1;
                        z1 = b0 * u - a1 * y1;
                        let y2 = b0 * y1 + z2;
                        z2 = b0 * y1 - a1 * y2;
                        let y3 = b0 * y2 + z3;
                        z3 = b0 * y2 - a1 * y3;
                        let y = b0 * y3 + z4;
                        z4 = b0 * y3 - a1 * y;
                        out[k] = y;
                    }
                    st.z1 = sanitize(z1);
                    st.z2 = sanitize(z2);
                    st.z3 = sanitize(z3);
                    st.z4 = sanitize(z4);
                }
                UgenOp::Comb {
                    input,
                    delay,
                    decay,
                    ..
                } => {
                    let bx = &prev_bufs[*input][..len];
                    let bd = &prev_bufs[*delay][..len];
                    let bdec = &prev_bufs[*decay][..len];
                    let st = &mut self.states[idx];
                    if let Some(ring) = &mut st.delay {
                        if self.graph.nodes[*delay].rate == Rate::Scalar
                            && self.graph.nodes[*decay].rate == Rate::Scalar
                        {
                            let d_secs = bd[0].clamp(0.0001, MAX_DELAY_SECS);
                            let dec = bdec[0];
                            let d_samples = (d_secs * sr).max(1.0);
                            let fb = if dec.abs() < 1e-6 {
                                0.0
                            } else {
                                let mag = 0.001_f64.powf(d_secs / dec.abs()).clamp(0.0, 0.999);
                                if dec < 0.0 { -mag } else { mag }
                            };
                            for k in 0..len {
                                let y = ring.read_linear(d_samples);
                                ring.push(bx[k] + y * fb);
                                out[k] = y;
                            }
                        } else {
                            for k in 0..len {
                                let d_secs = bd[k].clamp(0.0001, MAX_DELAY_SECS);
                                let dec = bdec[k];
                                let d_samples = (d_secs * sr).max(1.0);
                                let fb = if dec.abs() < 1e-6 {
                                    0.0
                                } else {
                                    let mag = 0.001_f64.powf(d_secs / dec.abs()).clamp(0.0, 0.999);
                                    if dec < 0.0 { -mag } else { mag }
                                };
                                let y = ring.read_linear(d_samples);
                                ring.push(bx[k] + y * fb);
                                out[k] = y;
                            }
                        }
                    } else {
                        out.copy_from_slice(bx);
                    }
                }
                UgenOp::FreeVerb {
                    input,
                    mix,
                    room,
                    damp,
                } => {
                    let bx = &prev_bufs[*input][..len];
                    let bm = &prev_bufs[*mix][..len];
                    let br = &prev_bufs[*room][..len];
                    let bd = &prev_bufs[*damp][..len];
                    let st = &mut self.states[idx];
                    if let Some(rev) = &mut st.reverb {
                        if self.graph.nodes[*mix].rate == Rate::Scalar
                            && self.graph.nodes[*room].rate == Rate::Scalar
                            && self.graph.nodes[*damp].rate == Rate::Scalar
                        {
                            let m = bm[0].clamp(0.0, 1.0);
                            let dry_g = 1.0 - m;
                            let r = br[0];
                            let d = bd[0];
                            for k in 0..len {
                                let x = bx[k];
                                let wet = rev.process(x, r, d);
                                out[k] = x * dry_g + wet * m;
                            }
                        } else {
                            for k in 0..len {
                                let m = bm[k].clamp(0.0, 1.0);
                                let wet = rev.process(bx[k], br[k], bd[k]);
                                out[k] = bx[k] * (1.0 - m) + wet * m;
                            }
                        }
                    } else {
                        out.copy_from_slice(bx);
                    }
                }
                UgenOp::OutBus { channel, input, .. } => {
                    let src = &prev_bufs[*input][..len];
                    let dst = if (*channel & 1) == 0 {
                        &mut out_l[..len]
                    } else {
                        &mut out_r[..len]
                    };
                    for (d, &s) in dst.iter_mut().zip(src.iter()) {
                        *d += sanitize(s * voice_gain);
                    }
                    out.copy_from_slice(src);
                }
                _ => {
                    // General fallback for all remaining audio-rate UGens.
                    for k in 0..len {
                        let op = &self.graph.nodes[idx].op;
                        op.for_each_input(|inp| {
                            if self.needs_buf[inp] {
                                self.values[inp] = prev_bufs[inp][k];
                            }
                        });
                        self.eval_node_scalar(
                            idx,
                            eff_freq,
                            eff_gate,
                            voice_gain,
                            [0.0, 0.0],
                            &mut dummy_buses,
                            buffers,
                            sr,
                            inv_sr,
                            sr,
                            &mut dummy_bus_flag,
                        );
                        out[k] = self.values[idx];
                    }
                }
            }
            self.values[idx] = out[len - 1];
        }

        // 4. Mix implicit outputs when the graph doesn't use explicit `OutBus`.
        if !self.graph.writes_explicit_bus {
            match self.graph.outputs.as_slice() {
                [] => {}
                [mono] => {
                    let src = &bufs[*mono][..len];
                    for k in 0..len {
                        let v = sanitize(src[k] * voice_gain);
                        out_l[k] += v;
                        out_r[k] += v;
                    }
                }
                [left_id, right_id, ..] => {
                    let bl = &bufs[*left_id][..len];
                    let br = &bufs[*right_id][..len];
                    for k in 0..len {
                        out_l[k] += sanitize(bl[k] * voice_gain);
                        out_r[k] += sanitize(br[k] * voice_gain);
                    }
                }
            }
        }
    }
}

#[inline]
pub(super) fn biquad_block_const(st: &mut NodeState, input: &[f64], output: &mut [f64]) {
    let (b0, b1, b2, a1, a2) = (st.bq_b0, st.bq_b1, st.bq_b2, st.bq_a1, st.bq_a2);
    let (mut x1, mut x2, mut z1, mut z2) = (st.x1, st.x2, st.z1, st.z2);
    for (&x, y_slot) in input.iter().zip(output.iter_mut()) {
        let y = b0 * x + b1 * x1 + b2 * x2 - a1 * z1 - a2 * z2;
        x2 = x1;
        x1 = x;
        z2 = z1;
        z1 = y;
        *y_slot = y;
    }
    if !z1.is_finite() || z1.abs() > 64.0 || !z2.is_finite() || z2.abs() > 64.0 {
        for slot in output.iter_mut() {
            *slot = sanitize(*slot);
        }
        z1 = sanitize(z1);
        z2 = sanitize(z2);
    }
    st.x1 = x1;
    st.x2 = x2;
    st.z1 = z1;
    st.z2 = z2;
}
