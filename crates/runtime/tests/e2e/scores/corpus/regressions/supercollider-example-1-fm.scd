// @by SuperCollider examples
// @origin https://supercollider.github.io/examples.html
// @duration 4
{ SinOsc.ar(SinOsc.kr([1, 3]).exprange(100, 2e3), 0, 0.2) }.play
