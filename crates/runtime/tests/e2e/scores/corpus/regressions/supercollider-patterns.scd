// @by rustel
// @origin regressions
// @duration 4
SynthDef(\scLead, { |freq = 440, cutoff = 1800, amp = 0.25|
    var sig = MoogFF.ar(Saw.ar(freq) + Blip.ar(freq, 8) * 0.2, cutoff, 1.5);
    var env = EnvGen.kr(Env.perc(0.005, 0.25), doneAction: 2);
    Out.ar(0, Pan2.ar(sig * env * amp, 0));
}).add;

SynthDef(\scBass, { |freq = 110, amp = 0.25|
    Out.ar(0, Pan2.ar(MoogFF.ar(Saw.ar(freq), 900, 2.0) * amp, 0));
}).add;

Pdef(\mel, Pbind(
    \instrument, \scLead,
    \scale, Scale.dorian,
    \root, 2,
    \octave, 4,
    \degree, Pseq([0, 2, [4, 6], 7], inf),
    \strum, 0.03,
    \cutoff, Pkey(\degree) * 180 + 900,
    \dur, Pseq([0.25, 0.25, 0.5], inf),
    \amp, Pbrown(0.18, 0.35, 0.04, inf)
));
Pdef(\mel).quant = 4;
Pbindef(\mel, \ctranspose, 3);

Ppar([
    Pbind(\detune, 1.5) <> Pdef(\mel),
    Pmono(\scBass, \degree, Pseq([0, 0, 3, 5], inf), \octave, 3, \dur, 0.5)
]).play;
