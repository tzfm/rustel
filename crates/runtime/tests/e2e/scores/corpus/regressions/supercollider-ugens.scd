// @by rustel
// @origin regressions
// @duration 4
{
    var trig = Impulse.kr(6);
    var freq = Demand.kr(trig, 0, Dseq([220, 277.18, 329.63, 440], inf));
    var pluck = Pluck.ar(WhiteNoise.ar(0.3), trig, 0.1, freq.reciprocal, 2.0, 0.4);
    var pm = PMOsc.ar(freq, freq * 2, 1.4) * 0.2;
    var filt = MoogFF.ar(VarSaw.ar(freq * 0.5, 0, 0.3) + pm, 1600, 2.1);
    var modal = Klank.ar(
        [[440, 880, 1320], [0.3, 0.2, 0.1], [0.4, 0.3, 0.2]],
        Decay.ar(trig, 0.02) * WhiteNoise.ar(0.1)
    );
    var wet = CombL.ar(filt + pluck + modal, 0.2, 0.04, 0.6);
    Out.ar(0, Limiter.ar(GVerb.ar(LeakDC.ar(wet), 18, 1.4, 0.5) * 0.3, 0.9));
}.play
