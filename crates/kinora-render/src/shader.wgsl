// Kinora compositor. Every layer is one quad drawn with this shader; `kind` picks the effect.

struct U {
    out_size: vec2<f32>,
    kind: u32,
    samples: u32,
    quad: vec4<f32>,   // drawn quad (px)
    rect: vec4<f32>,   // frame / clip rect (px)
    prm: vec4<f32>,    // radius, softness, opacity, extra
    c1: vec4<f32>,
    c2: vec4<f32>,
    view: vec4<f32>,   // ox, oy, size, angle
    pview: vec4<f32>,  // previous ox, oy, size, -
    crop: vec4<f32>,   // texture uv crop x, y, w, h
    vel: vec4<f32>,    // velocity px (x, y), mirror, clip-radius
};

@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) px: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0)
    );
    let c = corners[vi];
    let px = u.quad.xy + c * u.quad.zw;
    let ndc = vec2<f32>(px.x / u.out_size.x * 2.0 - 1.0, 1.0 - px.y / u.out_size.y * 2.0);
    var o: VOut;
    o.pos = vec4<f32>(ndc, 0.0, 1.0);
    o.px = px;
    return o;
}

fn sd_rrect(p: vec2<f32>, r: vec4<f32>, rad: f32) -> f32 {
    let half = r.zw * 0.5;
    let c = r.xy + half;
    let rr = min(rad, min(half.x, half.y));
    let q = abs(p - c) - half + vec2<f32>(rr, rr);
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - rr;
}

fn aa(d: f32) -> f32 {
    return clamp(0.5 - d, 0.0, 1.0);
}

@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    let p = i.px;
    switch u.kind {
        // background gradient / solid
        case 0u: {
            let a = u.view.w;
            let dir = vec2<f32>(sin(a), -cos(a));
            let n = (p / u.out_size) - vec2<f32>(0.5, 0.5);
            let t = clamp(dot(n, dir) / (abs(dir.x) * 0.5 + abs(dir.y) * 0.5) * 0.5 + 0.5, 0.0, 1.0);
            // tiny dither against banding
            let dither = (fract(sin(dot(p, vec2<f32>(12.9898, 78.233))) * 43758.5453) - 0.5) / 255.0;
            return vec4<f32>(mix(u.c1.rgb, u.c2.rgb, t) + vec3<f32>(dither), 1.0);
        }
        // soft shadow
        case 1u: {
            let d = sd_rrect(p, u.rect, u.prm.x);
            let soft = max(u.prm.y, 1.0);
            let a = 1.0 - smoothstep(-soft, soft, d);
            return vec4<f32>(0.0, 0.0, 0.0, a * u.prm.z);
        }
        // screen content with zoom + motion blur, rounded clip
        case 2u: {
            let mask = aa(sd_rrect(p, u.rect, u.prm.x));
            if (mask <= 0.0) { discard; }
            let uv0 = (p - u.rect.xy) / u.rect.zw;
            let n = max(u.samples, 1u);
            var col = vec4<f32>(0.0);
            for (var k = 0u; k < n; k = k + 1u) {
                let t = (f32(k) + 0.5) / f32(n);
                let o = mix(u.pview.xy, u.view.xy, t);
                let s = mix(u.pview.z, u.view.z, t);
                let c = o + uv0 * s;
                let uv = u.crop.xy + c * u.crop.zw;
                col = col + textureSampleLevel(tex, samp, uv, 0.0);
            }
            col = col / f32(n);
            return vec4<f32>(col.rgb, mask);
        }
        // cursor (textured quad, clipped to the frame, motion blur along velocity)
        case 3u: {
            let clip = aa(sd_rrect(p, u.rect, u.vel.w));
            if (clip <= 0.0) { discard; }
            let n = max(u.samples, 1u);
            var acc = vec4<f32>(0.0);
            for (var k = 0u; k < n; k = k + 1u) {
                let t = (f32(k) + 0.5) / f32(n) - 0.5;
                let q = p + u.vel.xy * t;
                let uv = (q - u.c2.xy) / u.c2.zw;
                if (uv.x >= 0.0 && uv.y >= 0.0 && uv.x <= 1.0 && uv.y <= 1.0) {
                    let c = textureSampleLevel(tex, samp, uv, 0.0);
                    acc = acc + vec4<f32>(c.rgb * c.a, c.a);
                }
            }
            acc = acc / f32(n);
            if (acc.a <= 0.001) { discard; }
            return vec4<f32>(acc.rgb / acc.a, acc.a * u.prm.z * clip);
        }
        // click ripple ring (prm.w = 0), soft halo disc (1), ring with a notch at the top-right (2)
        case 4u: {
            let c = u.quad.xy + u.quad.zw * 0.5;
            let r = u.prm.x;
            let w = u.prm.y;
            let clip = aa(sd_rrect(p, u.rect, u.vel.w));
            var a = 0.0;
            if (u.prm.w > 0.5 && u.prm.w < 1.5) {
                let k = clamp(1.0 - length(p - c) / max(r, 1.0), 0.0, 1.0);
                a = k * k * (3.0 - 2.0 * k) * u.prm.z * clip;
            } else {
                let d = abs(length(p - c) - r) - w * 0.5;
                a = aa(d) * u.prm.z * clip;
                if (u.prm.w > 1.5) {
                    // a ~50° gap centred on the top-right diagonal
                    let v = normalize(p - c + vec2<f32>(0.0001, 0.0));
                    let cosang = dot(v, vec2<f32>(0.7071, -0.7071));
                    a = a * (1.0 - smoothstep(0.88, 0.92, cosang));
                }
            }
            if (a <= 0.0) { discard; }
            return vec4<f32>(u.c1.rgb, a);
        }
        // camera bubble: cover-crop, mirror, rounded
        case 5u: {
            let d = sd_rrect(p, u.quad, u.prm.x);
            let mask = aa(d);
            if (mask <= 0.0) { discard; }
            var uv = (p - u.quad.xy) / u.quad.zw;
            if (u.vel.z > 0.5) { uv.x = 1.0 - uv.x; }
            let tuv = u.crop.xy + uv * u.crop.zw;
            let c = textureSampleLevel(tex, samp, tuv, 0.0);
            // subtle inner border
            let border = clamp(1.0 - abs(d + 1.0) / 1.5, 0.0, 1.0) * 0.18;
            return vec4<f32>(mix(c.rgb, vec3<f32>(1.0), border), mask * u.prm.z);
        }
        // privacy mask: blur (prm.w = 0) or pixelate (prm.w = 1) the screen under c1
        case 7u: {
            let clip = aa(sd_rrect(p, u.rect, u.prm.x));
            let m = aa(sd_rrect(p, u.c1, 6.0));
            let a = clip * m * u.prm.z;
            if (a <= 0.0) { discard; }
            var q = p;
            if (u.prm.w > 0.5) {
                let block = 6.0 + u.prm.y * 34.0;
                q = (floor((p - u.c1.xy) / block) + vec2<f32>(0.5)) * block + u.c1.xy;
            }
            let uv0 = (q - u.rect.xy) / u.rect.zw;
            let c = u.view.xy + uv0 * u.view.z;
            let uvc = u.crop.xy + c * u.crop.zw;
            var col = vec4<f32>(0.0);
            if (u.prm.w > 0.5) {
                col = textureSampleLevel(tex, samp, uvc, 0.0);
            } else {
                // disc blur: 64 golden-angle taps with a per-pixel random rotation (no ghosting)
                let r = (0.008 + u.prm.y * 0.045) * u.view.z * u.crop.zw;
                let rot = fract(sin(dot(p, vec2<f32>(12.9898, 78.233))) * 43758.5453) * 6.2831853;
                for (var k = 0; k < 64; k = k + 1) {
                    let fk = f32(k) + 0.5;
                    let rad = sqrt(fk / 64.0);
                    let ang = fk * 2.3999632 + rot;
                    let o = vec2<f32>(cos(ang), sin(ang)) * rad * r;
                    col = col + textureSampleLevel(tex, samp, uvc + o, 0.0);
                }
                col = col / 64.0;
            }
            return vec4<f32>(col.rgb, a);
        }
        // highlight: darken the frame outside c1
        case 8u: {
            let clip = aa(sd_rrect(p, u.rect, u.prm.x));
            if (clip <= 0.0) { discard; }
            let d = sd_rrect(p, u.c1, u.prm.y);
            let outside = smoothstep(-u.prm.w, u.prm.w, d);
            let a = outside * u.prm.z * clip;
            if (a <= 0.001) { discard; }
            return vec4<f32>(0.0, 0.0, 0.0, a);
        }
        // plain image overlay
        default: {
            let uv = (p - u.quad.xy) / u.quad.zw;
            let c = textureSampleLevel(tex, samp, uv, 0.0);
            return vec4<f32>(c.rgb, c.a * u.prm.z);
        }
    }
}
