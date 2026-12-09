// @by rustel
// @origin regressions
// @duration 4
s.waitForBoot {
    ~fxBus = Bus.audio(s, 2);
    ~wt = Buffer.sine1(s, [1, 0.5, 0.25, 0.125]);
    ~srcGrp = Group.head(s);
    ~fxGrp = Group.after(~srcGrp);

    SynthDef(\wtVoice, { |out = 0, freq = 220|
        Out.ar(out, Pan2.ar(Osc.ar(~wt, freq) * 0.22, 0));
    }).add;

    SynthDef(\fxVerb, { |in = 2, out = 0|
        var sig = In.ar(in, 2);
        Out.ar(out, FreeVerb2.ar(sig[0], sig[1], 0.35, 0.7, 0.4));
    }).add;

    ~s1 = Synth(\wtVoice, [\out, ~fxBus, \freq, 220], ~srcGrp);
    ~fx = Synth(\fxVerb, [\in, ~fxBus, \out, 0], ~fxGrp);
    ~s1.set(\freq, 277.18);
};
