// One light, one sky and one material carry the whole page.
const SKY = `
uniform vec3 uZenith, uHorizon, uNadir, uSun, uSunColor, uGlow; uniform float uSunSize, uHaze;
float h21(vec2 p){ vec3 q = fract(vec3(p.xyx) * .1031); q += dot(q, q.yzx + 33.33); return fract((q.x + q.y) * q.z); }
float noise(vec2 p){ vec2 i = floor(p), f = fract(p); f = f*f*(3.-2.*f); return mix(mix(h21(i), h21(i+vec2(1,0)), f.x), mix(h21(i+vec2(0,1)), h21(i+vec2(1,1)), f.x), f.y); }
// The light that comes from direction d. soft = 1 is the blurred sky a dull thing mirrors.
vec3 sky(vec3 d, float soft){
  float y = d.y, w = mix(.34, .9, soft);
  vec3 c = mix(uHorizon, uZenith, 1. - exp(-max(y, 0.) / w * 1.6));
  c = mix(c, uNadir, smoothstep(.02, -w, y));
  float s = max(dot(d, uSun), 0.);
  c += uGlow * (pow(s, 5.) * .5 + pow(s, 28.) * (1. - .7 * soft));
  c += uSunColor * mix(smoothstep(1. - uSunSize, 1. - uSunSize * .1, s), pow(s, 60.) * .35, soft);
  return c;
}`

export const PLATE_VS = `
layout(location=0) in vec3 aAt; layout(location=1) in vec3 aNormal;
layout(location=2) in vec4 aByte; // value, kind, random, random
uniform sampler2DArray uPos, uTurn, uMood;
uniform float uFrom, uTo, uBlend, uTime, uArc, uSwirl, uCalm, uWave, uThick; uniform vec4 uRay0; uniform vec3 uRay1; uniform float uTouch;
uniform mat4 uView, uProj, uShade; uniform float uFlip;
out vec3 vAt, vNormal, vEdge; out vec4 vByte, vMood; out vec4 vShade; out float vDepth; flat out int vId;
vec3 turn(vec4 q, vec3 v){ return v + 2. * cross(q.xyz, cross(q.xyz, v) + q.w * v); }
vec4 qmul(vec4 a, vec4 b){ return vec4(a.w*b.xyz + b.w*a.xyz + cross(a.xyz, b.xyz), a.w*b.w - dot(a.xyz, b.xyz)); }
void main(){
  ivec2 at = ivec2(gl_InstanceID & 255, gl_InstanceID >> 8);
  vec4 pa = texelFetch(uPos, ivec3(at, int(uFrom)), 0), pb = texelFetch(uPos, ivec3(at, int(uTo)), 0);
  vec4 qa = texelFetch(uTurn, ivec3(at, int(uFrom)), 0), qb = texelFetch(uTurn, ivec3(at, int(uTo)), 0);
  vec4 ma = texelFetch(uMood, ivec3(at, int(uFrom)), 0), mb = texelFetch(uMood, ivec3(at, int(uTo)), 0);
  float late = mix(mb.a, .5, uCalm) * .55, k = clamp((uBlend - late) / .45, 0., 1.); k = k*k*k*(k*(k*6.-15.)+10.);
  vec3 r = vec3(aByte.zw, fract(aByte.z * 7.13 + aByte.w * 3.7)) - .5;
  float air = sin(3.14159265 * k) * (1. - uCalm);
  vec3 p = mix(pa.xyz, pb.xyz, k);
  vec3 way = pb.xyz - pa.xyz; float far = length(way);
  p += air * (r * uArc + cross(normalize(way + 1e-4), normalize(r + 1e-4)) * uSwirl * min(far, 12.) * .18 + vec3(0., uArc * .35, 0.));
  if (dot(qa, qb) < 0.) qb = -qb;
  vec4 q = normalize(mix(qa, qb, k));
  float spin = air * (2.5 + 5. * aByte.w); q = qmul(q, vec4(normalize(r + 1e-3) * sin(spin), cos(spin)));
  vec4 mood = mix(ma, mb, k); float size = mix(pa.w, pb.w, k);
  vec3 up = turn(q, vec3(0., 0., 1.));
  // Everything breathes a little, and the plates make way for a finger.
  float sway = sin(uTime * .55 + p.x * .35 + p.z * .28) * .6 + sin(uTime * .37 - p.z * .19 + p.y * .4) * .4;
  p += up * sway * uWave * (1. - uCalm);
  vec3 to = p - uRay0.xyz; float along = max(dot(to, uRay1), 0.); vec3 off = to - uRay1 * along; float d2 = dot(off, off), reach = uRay0.w * (.35 + along * .055);
  float near = exp(-d2 / (reach * reach)) * uTouch;
  p += (normalize(off + 1e-3) * .35 + up * (.8 + .5 * sin(uTime * 3. + aByte.z * 6.))) * near * size * 3.2;
  float tip = near * 1.1; vec3 ax = normalize(cross(up, off + 1e-3) + 1e-4); q = qmul(vec4(ax * sin(tip * .5), cos(tip * .5)), q);
  vec3 local = aAt * vec3(1., 1., uThick * (.55 + aByte.x)) * size;
  vAt = p + turn(q, local); vNormal = turn(q, aNormal); vEdge = aAt; vByte = aByte; vMood = mood; vMood.a = near; vId = gl_InstanceID;
  if (uFlip > .5) vAt.y = -vAt.y, vNormal.y = -vNormal.y;
  vec4 v = uView * vec4(vAt, 1.); vDepth = -v.z; vShade = uShade * vec4(vAt + vNormal * .03, 1.);
  gl_Position = uProj * v; if (size < .0005) gl_Position = vec4(2., 2., 2., 1.);
}`

export const SHADE_FS = `void main(){}`

export const PLATE_FS = SKY + `
in vec3 vAt, vNormal, vEdge; in vec4 vByte, vMood; in vec4 vShade; in float vDepth; flat in int vId;
uniform vec3 uEye, uFog; uniform float uFogFar, uIris, uDim, uTimeF, uFocus, uLens, uShadow, uFlipF, uPick, uAmbient; uniform sampler2DShadow uShadeMap; uniform float uShadeSize, uSolid;
out vec4 color;
// Thin-film interference, which is where real mother-of-pearl gets its color. The film is as thick as the
// place in the shell makes it, and each byte adds up to 95 nanometres of its own.
vec3 film(float byte, float c){
  float field = sin(vAt.x * .21 + vAt.y * .33 + 1.3) + sin(vAt.y * .17 - vAt.z * .13) + .6 * sin(vAt.z * .31 + vAt.x * .37);
  float d = 300. + 46. * field + 95. * byte, path = 2. * 1.53 * d * sqrt(1. - (1. - c*c) / (1.53*1.53));
  vec3 w = .5 + .5 * cos(6.2831853 * path / vec3(640., 545., 455.) + 3.14159265);
  return mix(vec3(dot(w, vec3(.33))), w, .72);
}
float lit(){
  if (uShadow < .5) return 1.;
  vec3 s = vShade.xyz * .5 + .5; if (any(lessThan(s, vec3(0.))) || any(greaterThan(s, vec3(1.)))) return 1.;
  s.z -= .0016; float o = 0., e = 1.4 / uShadeSize;
  o += texture(uShadeMap, s + vec3(-e, -e*.4, 0.)); o += texture(uShadeMap, s + vec3(e*.4, -e, 0.));
  o += texture(uShadeMap, s + vec3(e, e*.4, 0.)); o += texture(uShadeMap, s + vec3(-e*.4, e, 0.));
  vec2 m = abs(s.xy - .5) * 2.; return mix(1., o * .25, smoothstep(1., .82, max(m.x, m.y)) * smoothstep(1., .9, s.z));
}
void main(){
  if (uFlipF > .5 && vAt.y > 0.) discard;
  vec3 n = normalize(vNormal), v = normalize(uEye - vAt); if (dot(n, v) < 0.) n = -n;
  float c = max(dot(n, v), 0.), f = pow(1. - c, 5.), kind = vByte.y;
  float steel = step(.5, kind) * step(kind, 1.5), secret = step(1.5, kind) * step(kind, 2.5), code = step(2.5, kind);
  vec3 r = reflect(-v, n); float shade = lit(), sun = max(dot(n, uSun), 0.) * shade;
  vec3 sharp = sky(r, .12), soft = sky(n, 1.);
  vec3 irid = film(vByte.x, c);
  // Mother-of-pearl: pale by itself, and colored where it mirrors.
  vec3 body = mix(vec3(.74,.70,.66), vec3(.62,.65,.68), vByte.x);
  vec3 tint = mix(vec3(1.), .40 + 1.05 * irid, uIris);
  vec3 pearl = body * (soft * uAmbient + uSunColor * sun * .07) * mix(vec3(1.), .55 + .9 * irid, .7 * uIris) * mix(.45, 1., shade) + sharp * tint * (.40 + .60 * f) + uSunColor * pow(max(dot(r, uSun), 0.), 90.) * shade * tint * .25;
  vec3 metal = sharp * mix(vec3(.50,.58,.64), vec3(.9), f) * (.75 + .3 * vByte.x) + soft * vec3(.07,.09,.10) + uSunColor * pow(max(dot(r, uSun), 0.), 50.) * .3 * shade;
  // What only the two devices know: dark glass, lit from inside.
  vec3 glass = sharp * (.10 + .9 * f) + soft * .04 + film(vByte.x, .75) * vec3(.9,1.,1.1) * (.06 + 1.5 * vMood.r) * (.35 + .65 * c);
  vec3 cipher = soft * vec3(.16,.19,.20) + sharp * (.16 + .8 * f) * mix(vec3(.75,.85,.88), irid * 1.3, .35);
  vec3 col = pearl * (1. - steel - secret - code) + metal * steel + glass * secret + cipher * code;
  float line = max(abs(vEdge.x), max(abs(dot(vEdge.xy, vec2(.5, .8660254))), abs(dot(vEdge.xy, vec2(-.5, .8660254)))));
  col *= mix(.72, 1., smoothstep(-.4, .5, vEdge.z)); // the underside and the rim sit in their own shadow
  vec3 gold = sharp * vec3(1.25,.80,.34) + soft * vec3(.42,.22,.05) + vec3(1.,.52,.12) * (.16 + .5 * smoothstep(.55, .87, line));
  col = mix(col, gold, vMood.g);
  col += irid * vec3(1.,.97,.93) * vMood.r * (1. - secret) * .9;
  col = mix(col, vec3(dot(col, vec3(.3,.5,.2))) * vec3(.80,.90,.94) * .62, uDim * (1. - vMood.r));
  col *= 1. - .85 * vMood.b;
  col += irid * vMood.a * .55;
  if (abs(uPick - float(vId)) < .5) col = mix(col, vec3(1.), .25) + vec3(.9,.85,.7) * smoothstep(.62, .86, line);
  float mist = 1. - exp(-pow(vDepth / uFogFar, 1.6)); vec3 toEye = normalize(vAt - uEye);
  vec3 air = mix(uFog, sky(toEye, .5), .55); col = mix(col, air, mist);
  color = vec4(min(col, vec3(24.)), clamp((vDepth - uFocus) / max(vDepth, .1) * uLens, -1., 1.) * .5 + .5);
  if (uSolid > .5) color.a = 1.;
}`

export const FULL_VS = `out vec2 uv; void main(){ uv = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 2.; gl_Position = vec4(uv * 2. - 1., uZ, 1.); }`
const full = (z) => FULL_VS.replace('uZ', z)
export const FULL = full('0.')

export const SKY_VS = full('.999999')
export const SKY_FS = SKY + `
in vec2 uv; out vec4 color; uniform mat4 uInvView; uniform vec2 uTan; uniform vec3 uEye, uFog; uniform float uTime, uLens, uStars, uShift;
void main(){
  vec3 d = normalize(mat3(uInvView) * vec3((uv * 2. - 1. - vec2(uShift, 0.)) * uTan, -1.));
  vec3 c = sky(d, 0.);
  vec2 q = d.xz / (abs(d.y) + .22); float cloud = noise(q * 1.3 + uTime * .012) * .55 + noise(q * 3.1 - uTime * .02) * .3 + noise(q * 7.) * .15;
  c *= mix(1., .86 + .3 * cloud, uHaze);
  if (uStars > 0.) { vec2 g = vec2(atan(d.x, -d.z) * 60., d.y * 90.), i = floor(g); float s = h21(i); vec2 o = fract(g) - .5; c += uStars * step(.965, s) * exp(-dot(o, o) * 90.) * (.4 + fract(s * 91.)) * smoothstep(0., .2, d.y); }
  color = vec4(c, clamp(uLens, 0., 1.) * .5 + .5);
}`

// Still water: it mirrors the plates, and the light bends on small waves.
export const WATER_VS = `
uniform mat4 uView, uProj; uniform vec3 uEye; out vec3 vAt; out float vDepth;
void main(){ vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 2. - 1.; vAt = vec3(uEye.x + p.x * 260., uLevel, uEye.z + p.y * 260.); vec4 v = uView * vec4(vAt, 1.); vDepth = -v.z; gl_Position = uProj * v; }`.replace('uLevel', '0.')
export const WATER_FS = SKY + `
in vec3 vAt; in float vDepth; out vec4 color; uniform sampler2D uMirror; uniform vec2 uSize; uniform vec3 uEye, uFog, uWater; uniform float uTime, uFogFar, uFocus, uLens, uRipple, uHas;
vec2 slope(vec2 p){ float e = .06; float a = noise(p*.9 + uTime*.22) + .5*noise(p*2.3 - uTime*.31) + .25*noise(p*5.2 + uTime*.4);
  p.x += e; float b = noise(p*.9 + uTime*.22) + .5*noise(p*2.3 - uTime*.31) + .25*noise(p*5.2 + uTime*.4); p.x -= e; p.y += e;
  float c = noise(p*.9 + uTime*.22) + .5*noise(p*2.3 - uTime*.31) + .25*noise(p*5.2 + uTime*.4); return vec2(b - a, c - a) / e; }
void main(){
  vec3 v = normalize(uEye - vAt); float far = 1. / (1. + vDepth * .06);
  vec2 s = slope(vAt.xz * .8) * uRipple * far; vec3 n = normalize(vec3(-s.x, 1., -s.y)), r = reflect(-v, n); r.y = abs(r.y);
  vec2 at = gl_FragCoord.xy / uSize; at += vec2(s.x, s.y * 1.8) * .035 * (.4 + 1. / (1. + vDepth * .02)); vec4 m = uHas > .5 ? texture(uMirror, at) : vec4(0.);
  vec3 c = mix(sky(r, .05), m.rgb, m.a); float f = .06 + .94 * pow(1. - max(dot(n, v), 0.), 5.);
  c = mix(uWater, c, mix(f, 1., .42)); c += uSunColor * pow(max(dot(r, uSun), 0.), 220.) * .5;
  float mist = 1. - exp(-pow(vDepth / uFogFar, 1.6)); c = mix(c, mix(uFog, sky(-v, .5), .55), mist);
  color = vec4(c, clamp((vDepth - uFocus) / max(vDepth, .1) * uLens, -1., 1.) * .5 + .5);
}`

export const DOWN_FS = `in vec2 uv; out vec4 color; uniform sampler2D uTex; uniform vec2 uPx; uniform float uFirst;
vec4 t(vec2 o){ vec4 c = texture(uTex, uv + o * uPx); if (uFirst > .5) { float l = max(c.r, max(c.g, c.b)); c.rgb *= smoothstep(.75, 2.2, l) / (1. + l * .08); } return c; }
void main(){ color = (t(vec2(0)) * 4. + t(vec2(1,1)) + t(vec2(-1,1)) + t(vec2(1,-1)) + t(vec2(-1,-1))) / 8.; }`
export const UP_FS = `in vec2 uv; out vec4 color; uniform sampler2D uTex, uAdd; uniform vec2 uPx; uniform float uMixIn;
vec3 t(vec2 o){ return texture(uTex, uv + o * uPx).rgb; }
void main(){ vec3 c = (t(vec2(-2,0)) + t(vec2(2,0)) + t(vec2(0,-2)) + t(vec2(0,2)) + 2. * (t(vec2(-1,1)) + t(vec2(1,1)) + t(vec2(-1,-1)) + t(vec2(1,-1)))) / 12.; color = vec4(c * uMixIn + texture(uAdd, uv).rgb, 1.); }`

// Depth of field: each pixel gathers from a disc as wide as its own blur.
export const LENS_FS = `in vec2 uv; out vec4 color; uniform sampler2D uTex; uniform vec2 uPx; uniform float uMost;
void main(){
  vec4 me = texture(uTex, uv); float mine = abs(me.a * 2. - 1.); vec3 sum = me.rgb; float all = 1.; 
  float a = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(.06711056, .00583715)))) * 6.28318;
  for (int i = 1; i <= 22; i++) { float rr = sqrt(float(i) / 22.), th = float(i) * 2.39996 + a; vec2 o = vec2(cos(th), sin(th)) * rr * uMost;
    vec4 s = texture(uTex, uv + o * uPx); float c = abs(s.a * 2. - 1.); c = s.a > me.a ? min(c, mine * 2.) : c; float w = smoothstep(rr - .12, rr + .12, c); sum += min(s.rgb, vec3(9.)) * w; all += w; }
  color = vec4(sum / all, mine);
}`

export const FINAL_FS = `in vec2 uv; out vec4 color; uniform sampler2D uTex, uBlur, uBloom; uniform float uExposure, uBloomUp, uHasBlur, uGrain, uTime, uEdge, uFade; uniform vec3 uFadeTo; uniform vec2 uSize;
vec3 neutral(vec3 c){ float x = min(c.r, min(c.g, c.b)), o = x < .08 ? x - 6.25 * x * x : .04; c -= o; float p = max(c.r, max(c.g, c.b)); if (p < .76) return c; float d = .24, q = 1. - d * d / (p + d - .76); c *= q / p; float g = 1. - 1. / (.15 * (p - q) + 1.); return mix(c, vec3(q), g); }
float h(vec2 p){ vec3 q = fract(vec3(p.xyx) * .1031); q += dot(q, q.yzx + 33.33); return fract((q.x + q.y) * q.z); }
void main(){
  vec2 d = uv - .5; vec4 s = texture(uTex, uv); vec3 c = s.rgb;
  if (uHasBlur > .5) { vec4 b = texture(uBlur, uv); c = mix(c, b.rgb, smoothstep(.04, .22, max(b.a, abs(s.a * 2. - 1.)))); }
  c += texture(uBloom, uv).rgb * uBloomUp; c *= uExposure * (1. - uEdge * dot(d, d) * 1.5);
  c = neutral(c); c = mix(c * 12.92, 1.055 * pow(max(c, 0.), vec3(1. / 2.4)) - .055, step(.0031308, c));
  c = mix(c, uFadeTo, uFade); c += (h(gl_FragCoord.xy + fract(uTime) * 91.) - .5) * uGrain; color = vec4(c, 1.);
}`
