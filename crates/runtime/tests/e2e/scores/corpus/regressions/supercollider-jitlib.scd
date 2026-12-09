// @by rustel
// @origin regressions
// @duration 4
ProxySpace.push(s);
~src = { Saw.ar([110, 110.5]) * 0.25 };
~src.fadeTime = 1.5;
~fx = { |in| in };
~fx[1] = \filter -> { |in| MoogFF.ar(in, 1200, 1.8) };
~src <>> ~fx;
~fx.play;
