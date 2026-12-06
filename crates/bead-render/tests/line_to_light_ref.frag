// B0480: "LtL Long hold (preview round 3+)" from the colour transition preview as is, but for baked noise, an integer
// dither, output-sized textures (no cover-fit), bottom-up flips and no colour lines. The version header is prepended at runtime.
// B0485: the same four softer constants as line_to_light.frag, so the comparison stays like for like.
// B0486: and the same lines' zone zL, from the cells' max(F, lz) the harness puts in Ts's place (unread here).
uniform sampler2D uFrom, uTo, uM1, uM2, uNoise;  // uM1 = focus F, lines' zone max(F, lz), distance Do, background order Tb; uM2 = role tint rgb, colour order Tc
uniform float uT, uSoft, uFromFlip, uToFlip;     // uSoft: 1 = clear subject, lower = no clear subject (lines toned down); flip 1 = rows bottom-up
in vec2 vUv;
out vec4 outColor;
vec3 toLin(vec3 c) { return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c)); }
vec3 toSrgb(vec3 l) { return mix(l * 12.92, 1.055 * pow(l, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, l)); }
float lum(vec3 c) { return dot(c, vec3(0.2126, 0.7152, 0.0722)); }
vec4 bic(sampler2D t, vec2 uv) {          // bicubic B-spline from 4 bilinear taps: the 256-wide maps upscale with no visible cells
  vec2 uMapSz = vec2(textureSize(t, 0)), st = uv * uMapSz - 0.5, i = floor(st), f = st - i, f2 = f * f, f3 = f2 * f;
  vec2 w0 = (1.0 - 3.0 * f + 3.0 * f2 - f3) / 6.0, w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0, w3 = f3 / 6.0, w2 = 1.0 - w0 - w1 - w3;
  vec2 g0 = w0 + w1, g1 = w2 + w3, h0 = (i + w1 / g0 - 0.5) / uMapSz, h1 = (i + w3 / g1 + 1.5) / uMapSz;
  return g0.y * (g0.x * texture(t, vec2(h0.x, h0.y)) + g1.x * texture(t, vec2(h1.x, h0.y)))
       + g1.y * (g0.x * texture(t, vec2(h0.x, h1.y)) + g1.x * texture(t, vec2(h1.x, h1.y)));
}
vec3 to(vec2 uv) { return texture(uTo, vec2(uv.x, abs(uToFlip - uv.y))).rgb; }
float lineArt(vec2 uv, vec2 e) {          // fine lines of the new picture itself (4 taps, e = tap offset); callers mask it to the subject
  vec3 dx = to(uv + vec2(e.x, 0.0)) - to(uv - vec2(e.x, 0.0));
  vec3 dy = to(uv + vec2(0.0, e.y)) - to(uv - vec2(0.0, e.y));
  float lx = lum(dx), ly = lum(dy);
  return smoothstep(0.06, 0.26, sqrt(lx * lx + ly * ly));
}
float dither(uvec2 p) {                   // integer hash (lowbias32), 0..1
  uint h = p.x * 0x8da6b343u + p.y * 0xd8163841u;
  h ^= h >> 16; h *= 0x7feb352du; h ^= h >> 15; h *= 0x846ca68bu; h ^= h >> 16;
  return float(h >> 8) / 16777216.0;
}
void main() {
  vec2 uvT = vUv, uvF = vec2(vUv.x, abs(uFromFlip - vUv.y));
  vec2 px = abs(vec2(dFdx(uvT.x), dFdy(uvT.y)));
  float t = uT;
  if (t >= 1.0) { outColor = vec4(to(uvT), 1.0); return; }
  vec3 a = toLin(texture(uFrom, uvF).rgb);
  float nz = texture(uNoise, uvT).r - 0.5;   // smooth static noise: bends fronts, never moves on its own
  vec4 m1 = bic(uM1, uvT), m2 = bic(uM2, uvT);
  float F = clamp(m1.r, 0.0, 1.0), Tb = m1.a, Tc = m2.a;
  vec3 tint = m2.rgb, glow = mix(tint / max(max(tint.r, max(tint.g, tint.b)), 0.05), vec3(1.0), 0.10);
  // Thin bright lines drawn corner to corner on a near-black subject; colour waits until the drawing is done.
  vec3 b = toLin(to(uvT));
  float zone = smoothstep(0.1, 0.6, F), zL = smoothstep(0.1, 0.6, clamp(m1.g, 0.0, 1.0)), Al = 0.02 + 0.15 * (uvT.x + uvT.y);
  float aL = smoothstep(Al, Al + 0.05, t), head = aL * (1.0 - smoothstep(Al + 0.05, Al + 0.14, t));
  float As = 0.46 + 0.20 * Tc + 0.04 * nz, rS = smoothstep(As - 0.08, As + 0.08, t);
  float Ab = 0.58 + 0.30 * Tb + 0.04 * nz, rB = smoothstep(Ab - 0.10, Ab + 0.10, t);
  float r = mix(rB, rS, F);
  vec3 a2 = a * (1.0 - smoothstep(0.0, 0.2, t) * (0.50 + 0.40 * zone));
  vec3 col = mix(a2, b, r) + tint * 4.0 * r * (1.0 - r) * 0.10;
  col += glow * lineArt(uvT, px * 0.9) * zL * uSoft * aL * (0.88 + 0.70 * head) * (1.0 - r);
  outColor = vec4(toSrgb(clamp(col, 0.0, 1.0)) + (dither(uvec2(gl_FragCoord.xy)) - 0.5) / 255.0, 1.0);   // dither against banding in the wide soft fronts
}
