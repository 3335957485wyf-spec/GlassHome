// GPU twin of `render/glass_fx.rs` (`paint_glass`) and of the integer box
// blur of `glass/blur.rs` (`downsample2`, `box_blur_h`, `box_blur_v`).
// The hoisted constants, the pass order and the 8-bit quantisation of the
// final composite live in `gfx/gpu/glass.rs`.
//
// Conventions: plane texel (x, y) is the pixel centre (x + 0.5, y + 0.5), the
// same as the CPU pixel loops, so every index maps 1:1. Every float that
// feeds a comparison, an index or the final quantisation is `precise`, so the
// shader evaluates each operation on its own (no fused multiply-add, no
// dot-product contraction) exactly like the Rust reference does.
//
// Texture slots
//   PSGlass : t0 copy of the current target content (composite only),
//             t1 raw plane, t2 blurred plane, t3 aurora per-column table
//   PSDown / PSBoxH / PSBoxV : t1 source
//
// `composite`: the CPU blends the glass over the existing pixels itself and,
// on the anti-aliased rim, overwrites the alpha instead of blending it. That
// cannot be expressed with a blend state (which also quantises the source and
// its alpha to 8 bits before blending), so PSGlass performs the blend in the
// shader over a copy of the target bound to t0 and writes plain pixels.

Texture2D<float4> tDst : register(t0);
Texture2D<float4> tPlane : register(t1);
Texture2D<float4> tBlur : register(t2);
Texture2D<float4> tAur : register(t3);
Texture2D<float4> tSrc : register(t1);

// ---------------------------------------------------------------------------
// Constant buffers (twin of `GlassCb` / `BlurCb` in glass.rs)
// ---------------------------------------------------------------------------
cbuffer GlassCb : register(b0) {
    float4 gShape;   // x, y, w, h — glass body rect in window px
    float4 gMid;     // cx, cy, hw, hh
    float4 gRrect;   // hw2, hh2, cr, r
    float4 gSdf;     // sdf_hwr, sdf_hhr, sdf_r, band
    float4 gRefr;    // refr, depth, max(sh.w, 1), unused
    float4 gTint;    // tint_a, tint rgb
    float4 gAcc0;    // a0 rgb, unused
    float4 gAcc1;    // a1 rgb, unused
    float4 gShadow;  // pal.shadow rgba
    float4 gHi;      // pal.hi rgba
    float4 gGlow;    // glow rgba
    float4 gFringe;  // fringe_tint rgb, unused
    float4 gLight;   // lo_x, lo_y, dark, mat
    float4 gProf;    // sheen_top, shade_k, sheen_k, spec_k
    float4 gMist;    // mist_haze, mist_grain, wash_k, rim_all
    float4 gShk;     // shadow_k, sh_dy, inv_sh, inv_contact
    float4 gRim;     // inv_glow, inv_shade, inv_rim, aur_lift
    float4 gEdge;    // 7s, 4.6s, 6s, 1.6s
    float4 gCau;     // 1.5s, 7.6s, 1.9s, 0.1s
    float4 gCau2;    // 4.2s, 1.4s, 7s, 1.8s
    float4 gCaustic; // ex, ey, norm, unused
    float4 gMisc;    // hover, surf_a, s, bk
    float4 gFall;    // fallback_col rgb, has_plane
    float4 gPlane;   // plane w, h, off_x (win_x - p.x), off_y (win_y - p.y)
    float4 gBlur;    // blur_w, blur_h, box_x0, max(hh, 1)
    float4 gFlags;   // composite, sharp_backdrop, has_surface_alpha, glow_on
    float4 gFlags2;  // aurora, mist, refr_on, unused
};

cbuffer BlurCb : register(b0) {
    float4 gBlurPass;   // x: width, y: height, z: radius, w: fixed-point inverse
};

// ---------------------------------------------------------------------------
// Twins of the Rust helpers
// ---------------------------------------------------------------------------

// Correctly rounded `x / y`, like the CPU's IEEE division: the shader `div`
// of the GPU is `rcp` + `mul` and lands 1 ulp off in about a third of the
// cases. `r = x - y * q0` is the exact residual (fused multiply-add), and
// `q0 * (1 + r / x)` rounds the quotient correctly. Scalar arguments only.
float fdiv(float x, float y) {
    precise float q0 = x / y;
    precise float r = mad(-y, q0, x);
    precise float e = (r != 0.0) ? r / x : 0.0;
    precise float q = mad(q0, e, q0);
    return q;
}

// Correctly rounded square root, like the CPU's: the GPU `sqrt` is 1 ulp off
// in about a sixth of the cases. `r = x - y * y` is the exact residual, so
// `y + r / (2 y)` rounds correctly. Scalar arguments only.
float fsqrt(float x) {
    precise float y = sqrt(x);
    precise float r = mad(-y, y, x);
    precise float e = (y != 0.0) ? r / (2.0 * y) : 0.0;
    return y + e;
}

// Integer channel levels (0..255) of an 8-bit texel. The UNORM decode is exact
// up to rounding, so `round(c * 255)` is the stored byte.
float3 lvl(float4 c) {
    return round(c.rgb * 255.0);
}

// `hash01`: static per-pixel hash in 0..1 (wrapping 32-bit integer math).
float hash01(int x, int y) {
    uint h = (uint(x) * 0x8DA6B343u) ^ (uint(y) * 0xD8163841u);
    h ^= h >> 13;
    h *= 0x5BD1E995u;
    h ^= h >> 15;
    return fdiv(float(h & 0xFFFFu), 65535.0);
}

// `smoothstep`
float sstep(float e0, float e1, float x) {
    precise float t = clamp(fdiv(x - e0, e1 - e0), 0.0, 1.0);
    precise float r = t * t * (3.0 - 2.0 * t);
    return r;
}

// `mix3`
float3 mix3(float3 a, float3 b, float t) {
    precise float3 r = a + (b - a) * t;
    return r;
}

// `gauss`
float gauss(float u) {
    precise float t = min(u * (1.0 / 2.6), 1.0);
    precise float k = 1.0 - t * t;
    precise float r = k * k;
    return r;
}

// `sheen_profile`
float sheen_profile(float t, float top, float bottom, float shade) {
    precise float a;
    if (t < 0.55) {
        a = top + (bottom - top) * sstep(0.0, 1.0, fdiv(t, 0.55));
    } else {
        a = bottom * (1.0 - sstep(0.0, 1.0, fdiv(t - 0.55, 0.45)));
    }
    if (shade > 0.0 && t > 0.72) {
        precise float u = fdiv(t - 0.72, 0.28);
        a -= shade * u * u;
    }
    return a;
}

// The corner constant of `sdf_rrect` lives in gSdf.
float sdf_rrect(float rx, float ry) {
    precise float qx = abs(rx) - gSdf.x;
    precise float qy = abs(ry) - gSdf.y;
    precise float d;
    if (qx > 0.0 && qy > 0.0) {
        d = fsqrt(qx * qx + qy * qy);
    } else {
        d = max(max(qx, qy), 0.0);
    }
    precise float r = d + min(max(qx, qy), 0.0) - gSdf.z;
    return r;
}

// `sdf_normal(rx, ry, hw, hh, r)`; `hw - r` / `hh - r` are gSdf.x / gSdf.y.
float2 sdf_normal(float rx, float ry) {
    precise float ax = abs(rx);
    precise float ay = abs(ry);
    precise float qx = ax - gSdf.x;
    precise float qy = ay - gSdf.y;
    float2 n;
    if (qx > 0.0 && qy > 0.0) {
        precise float l = max(fsqrt(qx * qx + qy * qy), 1.0e-5);
        n = float2(fdiv(qx, l), fdiv(qy, l));
    } else if (qx > qy) {
        n = float2(1.0, 0.0);
    } else {
        n = float2(0.0, 1.0);
    }
    if (rx < 0.0) {
        n.x = -n.x;
    }
    if (ry < 0.0) {
        n.y = -n.y;
    }
    return n;
}

// `glass::blur::sample_bilinear`, literally: point `Load`s at the integer
// texels with the same clamped coordinates and weights.
float3 sample_bilinear(Texture2D<float4> t, float fx, float fy, float fw, float fh) {
    int w = (int) fw;
    int h = (int) fh;
    precise float cx = clamp(fx, 0.0, float(w - 1));
    precise float cy = clamp(fy, 0.0, float(h - 1));
    int x0 = (int) cx;
    int y0 = (int) cy;
    int x1 = (x0 + 1 < w) ? x0 + 1 : x0;
    int y1 = (y0 + 1 < h) ? y0 + 1 : y0;
    precise float tx = cx - float(x0);
    precise float ty = cy - float(y0);
    float3 c00 = lvl(t.Load(int3(x0, y0, 0)));
    float3 c10 = lvl(t.Load(int3(x1, y0, 0)));
    float3 c01 = lvl(t.Load(int3(x0, y1, 0)));
    float3 c11 = lvl(t.Load(int3(x1, y1, 0)));
    precise float w11 = tx * ty;
    precise float w10 = tx - w11;
    precise float w01 = ty - w11;
    precise float w00 = 1.0 - tx - ty + w11;
    precise float r = (c00.r * w00 + c10.r * w10 + c01.r * w01 + c11.r * w11) * (1.0 / 255.0);
    precise float g = (c00.g * w00 + c10.g * w10 + c01.g * w01 + c11.g * w11) * (1.0 / 255.0);
    precise float b = (c00.b * w00 + c10.b * w10 + c01.b * w01 + c11.b * w11) * (1.0 / 255.0);
    return float3(r, g, b);
}

// `to_b`: plane coordinate -> blurred-plane coordinate.
float to_b(float q) {
    precise float r = (q + 0.5) * gMisc.w - 0.5;
    return r;
}

// Aurora ribbon falloff.
float band(float dist, float w) {
    float u = fdiv(dist, w);
    if (u < 1.0) {
        precise float k = 1.0 - u * u;
        precise float r = k * k;
        return r;
    }
    return 0.0;
}

float corner_at(float ux, float uy) {
    if (ux <= 0.0 || uy <= 0.0) {
        return 0.0;
    }
    return clamp(fdiv(pow(ux, gCaustic.x) * pow(uy, gCaustic.y), gCaustic.z), 0.0, 1.0);
}

// One channel of the aurora screen blend (three ribbons in sequence).
float aurora_ch(float v0, float c0, float c1, float c2, float k0, float k1, float k2, float dark) {
    precise float kk;
    precise float normal;
    precise float screen;
    precise float v = v0;
    kk = clamp(k0, 0.0, 1.0);
    normal = v + (c0 - v) * kk;
    screen = 1.0 - (1.0 - v) * (1.0 - clamp(c0 * kk, 0.0, 1.0));
    v = normal + (screen - normal) * dark;
    kk = clamp(k1, 0.0, 1.0);
    normal = v + (c1 - v) * kk;
    screen = 1.0 - (1.0 - v) * (1.0 - clamp(c1 * kk, 0.0, 1.0));
    v = normal + (screen - normal) * dark;
    kk = clamp(k2, 0.0, 1.0);
    normal = v + (c2 - v) * kk;
    screen = 1.0 - (1.0 - v) * (1.0 - clamp(c2 * kk, 0.0, 1.0));
    v = normal + (screen - normal) * dark;
    return v;
}

// 8-bit output of 0..1 floats, quantised like the CPU (`(v * 255 + 0.5) as u8`
// and `(v * 255 + 0.5).clamp(0, 255) as u8`, both a saturating round-half-up).
// The quarter-level bias keeps every level clear of any rounding boundary when
// the output merger converts float -> UNORM8.
float4 q8(float3 v, float a) {
    precise float3 k = clamp(floor(v * 255.0 + 0.5), 0.0, 255.0);
    precise float ka = clamp(floor(a * 255.0 + 0.5), 0.0, 255.0);
    return float4(k + 0.25, ka + 0.25) * (1.0 / 255.0);
}

// The same for values already in 0..255 levels: `(v + 0.5) as u8` /
// `(a + 0.5).min(255) as u8` of the composite branches, where `v` and `a`
// are the un-rounded sums `src * 255 + dst * inv`.
float4 q8lv(float3 v, float a) {
    precise float3 k = clamp(floor(v + 0.5), 0.0, 255.0);
    precise float ka = clamp(floor(a + 0.5), 0.0, 255.0);
    return float4(k + 0.25, ka + 0.25) * (1.0 / 255.0);
}

// ---------------------------------------------------------------------------
// Glass body (twin of the per-pixel loop of `paint_glass`)
// ---------------------------------------------------------------------------
float4 PSGlass(float4 pos : SV_Position) : SV_Target0 {
    const float3 WHITE = float3(1.0, 1.0, 1.0);
    int px = (int) pos.x;
    int py = (int) pos.y;
    bool composite = gFlags.x > 0.5;
    bool sharp_backdrop = gFlags.y > 0.5;
    bool has_surface_alpha = gFlags.z > 0.5;
    bool glow_on = gFlags.w > 0.5;
    bool aurora = gFlags2.x > 0.5;
    bool mist = gFlags2.y > 0.5;
    bool wide_bar = gFlags2.w > 0.5;
    bool has_plane = gFall.w > 0.5;

    // The current content of the target, as the CPU reads `data[idx]`:
    // channel levels and the alpha level.
    float4 dst = 0.0;
    if (composite) {
        dst = tDst.Load(int3(px, py, 0));
    }
    float3 dst_lv = lvl(dst);
    precise float dst_a = round(dst.a * 255.0);

    // ---- per row ----
    precise float fy = float(py) + 0.5;
    precise float ry = fy - gMid.y;
    precise float ly = fy - gShape.y;
    precise float ay = clamp(fdiv(ly, gShape.w), 0.0, 1.0);
    precise float sheen = sheen_profile(ay, gProf.x, fdiv(gProf.x, 3.0), gProf.y) * gProf.z;
    precise float top_row = clamp(1.0 - fdiv(ay, 0.58), 0.0, 1.0);

    // ---- per pixel ----
    precise float fx = float(px) + 0.5;
    precise float rx = fx - gMid.x;
    precise float lx = fx - gShape.x;
    float d = sdf_rrect(rx, ry);

    // ---- soft shadow + optional accent glow
    precise float sh_a = 0.0;
    precise float3 sh_rgb = gShadow.rgb;
    if (d > -1.2 && gShk.x > 0.0) {
        precise float d_sh = max(sdf_rrect(rx, ry - gShk.y), 0.0);
        precise float d_out = max(d, 0.0);
        precise float a1 = gShadow.a * gauss(d_sh * gShk.z) * 0.95;
        precise float a2 = gShadow.a * 0.40 * gauss(d_out * gShk.w);
        sh_a = (1.0 - (1.0 - a1) * (1.0 - a2)) * gShk.x;
        if (glow_on) {
            precise float ag = gGlow.a * 0.42 * gauss(d_out * gRim.x);
            if (ag > 0.002) {
                precise float inv = 1.0 - sh_a;
                precise float na = sh_a + ag * inv;
                precise float k = fdiv(1.0, max(na, 1.0e-4));
                sh_rgb = float3(
                    (sh_rgb.r * sh_a + gGlow.r * ag * inv) * k,
                    (sh_rgb.g * sh_a + gGlow.g * ag * inv) * k,
                    (sh_rgb.b * sh_a + gGlow.b * ag * inv) * k);
                sh_a = na;
            }
        }
    }

    // ---- outside the glass body: shadow (and glow) only
    if (d >= 0.5) {
        if (composite) {
            // Blend the shadow over the target; nothing to paint = untouched.
            [branch] if (sh_a <= 0.002) {
                discard;
            }
            precise float inv = 1.0 - sh_a;
            precise float3 o = sh_rgb * sh_a * 255.0 + dst_lv * inv;
            precise float oa = sh_a * 255.0 + dst_a * inv;
            return q8lv(o, oa);
        } else {
            [branch] if (sh_a <= 0.002) {
                return float4(0.0, 0.0, 0.0, 0.0);
            }
            return q8(sh_rgb * sh_a, sh_a);
        }
    }

    // ---- glass body
    precise float cov = clamp(0.5 - d, 0.0, 1.0);
    precise float edge = -d;
    precise float tint_local = gTint.x;
    precise float bent = 0.0;
    float3 behind = 0.0;
    bool has_behind = false;
    precise float3 col;
    [branch] if (has_plane) {
        // Raw-plane coordinate of the pixel centre (no slab shift).
        precise float base_u = fx + gPlane.z - 0.5;
        precise float base_v = fy + gPlane.w - 0.5;
        float3 c;
        [branch] if (gRefr.x > 0.0) {
            // Distance inside the rim (classic rounded-box SDF, px units).
            precise float qx = abs(lx - gRrect.x) - (gRrect.x - gRrect.z);
            precise float qy = abs(ly - gRrect.y) - (gRrect.y - gRrect.z);
            precise float ox = max(qx, 0.0);
            precise float oy = max(qy, 0.0);
            precise float dist_in = gRrect.z
                - (fsqrt(ox * ox + oy * oy) + min(max(qx, qy), 0.0));
            precise float k = min(1.0 - fdiv(dist_in, gSdf.w), 1.0);
            [branch] if (k > 0.0) {
                precise float bend = k * fsqrt(k);
                precise float amount = gRefr.y * bend;
                precise float sx = (lx < gRrect.x) ? -1.0 : 1.0;
                precise float sy = (ly < gRrect.y) ? -1.0 : 1.0;
                precise float nx = sx * ox;
                precise float ny = sy * oy;
                precise float nl = fsqrt(nx * nx + ny * ny);
                [branch] if (nl > 1.0e-4) {
                    nx = fdiv(nx, nl);
                    ny = fdiv(ny, nl);
                }
                precise float su = base_u + nx * amount;
                precise float sv = base_v + ny * amount;
                c = sample_bilinear(tBlur, to_b(su), to_b(sv), gBlur.x, gBlur.y);
                bent = bend;
            } else {
                c = sample_bilinear(tBlur, to_b(base_u), to_b(base_v), gBlur.x, gBlur.y);
            }
        } else {
            c = sample_bilinear(tBlur, to_b(base_u), to_b(base_v), gBlur.x, gBlur.y);
        }
        // The desktop behind this pixel, for the de-bleed solve.
        [branch] if (has_surface_alpha) {
            [branch] if (sharp_backdrop && bent == 0.0) {
                behind = c;
            } else {
                behind = sample_bilinear(tPlane, base_u, base_v, gPlane.x, gPlane.y);
            }
            has_behind = true;
        }
        [branch] if (bent > 0.0) {
            // Thin lit meniscus + less dye where light crosses less glass.
            precise float bevel = fdiv(5.0 * bent * gRefr.x, 255.0);
            c = float3(c.r + bevel, c.g + bevel, c.b + bevel);
            tint_local = gTint.x * (1.0 - 0.55 * bent * gRefr.x);
        }
        col = c;
    } else {
        col = gFall.rgb;
    }

    // ---- tint toward the material colour
    col = mix3(col, gTint.yzw, tint_local);

    // ---- diagonal two-stop accent wash (part of the material)
    {
        precise float ax = clamp(fdiv(lx, gRefr.z), 0.0, 1.0);
        precise float ay01 = ay;
        precise float bt = clamp(ax * 0.64 + ay01 * 0.36, 0.0, 1.0);
        precise float3 ac = gAcc0.rgb + (gAcc1.rgb - gAcc0.rgb) * bt;
        precise float top = top_row;
        precise float mixv;
        if (gMist.z == 2.0) {
            mixv = (7.0 + top * top * 10.0) / 256.0;
        } else if (gMist.z == 1.0) {
            precise float glow = wide_bar
                ? clamp(1.0 - (abs(ay01 - 0.30) / 0.60), 0.0, 1.0)
                : clamp(1.0 - abs(ax * 1.28 - ay01 - 0.12), 0.0, 1.0);
            mixv = glow * glow * 62.0 / 256.0 + top * top * 18.0 / 256.0;
        } else {
            mixv = (14.0 + top * top * 20.0) / 256.0;
        }
        mixv *= gLight.w;
        [branch] if (mixv > 0.0) {
            col = mix3(col, ac, clamp(mixv, 0.0, 1.0));
        }
    }

    // ---- aurora: flowing ribbons of accent light
    [branch] if (aurora) {
        int xi = px - (int) gBlur.z;
        float4 a = tAur.Load(int3(xi, 0, 0));          // y0, y1, y2, ray
        float3 c0 = tAur.Load(int3(xi, 1, 0)).rgb;     // column colour
        precise float f0 = band(abs(ay - a.x), 0.20);
        precise float f1 = band(abs(ay - a.y), 0.105);
        precise float f2 = band(abs(ay - a.z), 0.034);
        precise float lift = gRim.w * a.w;
        precise float k0 = f0 * lift * 1.12;
        precise float k1 = f1 * lift * 0.70;
        precise float k2 = f2 * lift * 0.85;
        precise float3 c1 = float3(
            c0.r + (1.0 - c0.r) * 0.24,
            c0.g + (1.0 - c0.g) * 0.24,
            c0.b + (1.0 - c0.b) * 0.24);
        precise float3 c2 = float3(
            c0.r + (1.0 - c0.r) * 0.64,
            c0.g + (1.0 - c0.g) * 0.64,
            c0.b + (1.0 - c0.b) * 0.64);
        precise float3 nc = float3(
            aurora_ch(col.r, c0.r, c1.r, c2.r, k0, k1, k2, gLight.z),
            aurora_ch(col.g, c0.g, c1.g, c2.g, k0, k1, k2, gLight.z),
            aurora_ch(col.b, c0.b, c1.b, c2.b, k0, k1, k2, gLight.z));
        col = clamp(nc, 0.0, 1.0);
    }

    // ---- mist haze: a soft fog gradient, no refraction involved
    [branch] if (gMist.x > 0.0) {
        precise float ax = clamp(fdiv(lx, gRefr.z), 0.0, 1.0);
        precise float diag = clamp(ax * 0.35 + ay * 0.65, 0.0, 1.0);
        precise float hz = gMist.x * (0.35 + 0.65 * diag);
        col = mix3(col, WHITE, hz);
    }

    // ---- specular sheen: two soft diagonal light streaks near the top-left
    [branch] if (gProf.w > 0.0) {
        precise float u = clamp(fdiv(lx, gRefr.z), 0.0, 1.0);
        precise float sd = u * 0.86 - ay * 0.52;
        precise float s1 = 1.0 - min(abs(fdiv(sd - 0.02, 0.085)), 1.0);
        precise float s2 = 1.0 - min(abs(fdiv(sd - 0.21, 0.030)), 1.0);
        precise float f = clamp(1.0 - ay, 0.0, 1.0);
        precise float fall = f * f;
        precise float spec = (s1 * s1 * 0.085 + s2 * s2 * 0.065)
            * fall
            * gProf.w
            * (0.85 + 0.45 * gMisc.x);
        col = mix3(col, WHITE, clamp(spec, 0.0, 0.35));
    }

    // ---- top sheen / bottom shade (classic vertical profile)
    [branch] if (sheen > 0.0) {
        col = mix3(col, WHITE, sheen);
    } else if (sheen < 0.0) {
        precise float k = 1.0 + sheen;
        col = col * k;
    }

    // ---- mist grain: a fixed monochrome dither, never shimmers
    [branch] if (mist) {
        precise float g = (hash01(px, py) - 0.5) * fdiv(gMist.y, 255.0);
        col = float3(col.r + g, col.g + g, col.b + g);
    }

    // ---- inner shading: physical edge lighting
    [branch] if (edge < gEdge.x) {
        float2 n = sdf_normal(rx, ry);
        precise float nx = n.x;
        precise float ny = n.y;
        precise float ndl = nx * gLight.x + ny * gLight.y;
        [branch] if (ndl < 0.0) {
            precise float e = min(edge * gRim.y, 1.0);
            precise float fall = (1.0 - e) * (1.0 - e);
            precise float shade = (-ndl) * fall * (0.20 + 0.16 * gLight.z);
            col = col * (1.0 - shade);
        } else {
            precise float e = min(edge * gRim.z, 1.0);
            precise float fall = (1.0 - e) * (1.0 - e);
            precise float rim = ndl * fsqrt(ndl) * fall * (0.72 + 0.28 * gMisc.x);
            col = mix3(col, gHi.rgb, clamp(rim * gHi.a, 0.0, 0.9) * 0.85);
        }
        [branch] if (gMist.w > 0.0) {
            // Fresnel-like environment reflection weighted by hemisphere.
            precise float ew = clamp(fdiv(edge, gEdge.y), 0.0, 1.0);
            precise float fw = (1.0 - ew) * (1.0 - ew);
            precise float up = clamp(0.5 - 0.5 * ny, 0.0, 1.0);
            precise float env = fw * (0.02 + 0.60 * max(ndl, 0.0) + 0.14 * up * up);
            precise float a = clamp(env * gMist.w * (0.75 + 0.5 * gMisc.x), 0.0, 0.7);
            col = mix3(col, gHi.rgb, a);
        }
        precise float lit = max(ndl, 0.0);
        // Hairline bevel: bright where it faces the light.
        precise float border = sstep(gEdge.w, gCau.w, edge)
            * (0.05 + 0.95 * lit * fsqrt(lit));
        col = mix3(col, gHi.rgb, clamp(border * (0.58 + 0.30 * (1.0 - gLight.z)), 0.0, 0.95));
        // Soft bounce light along the bottom rim.
        [branch] if (gMist.w > 0.0 && ry > 0.0) {
            precise float eb = clamp(fdiv(edge, gEdge.z), 0.0, 1.0);
            precise float fb = (1.0 - eb) * (1.0 - eb);
            precise float low = fb * clamp(fdiv(ry, gBlur.w), 0.0, 1.0);
            precise float a = clamp(low * (0.10 + 0.18 * gMist.w) * (0.8 + 0.4 * gMisc.x), 0.0, 0.4);
            col = mix3(col, gHi.rgb, a);
        }
        // ---- secondary refraction at the corners
        [branch] if (gMist.w > 0.0 && gRefr.x > 0.0 && (nx * ny) != 0.0) {
            // Main bottom-right caustic.
            precise float c_br = corner_at(nx, ny);
            [branch] if (c_br > 0.02) {
                precise float c = c_br * fsqrt(c_br) * (0.60 + 0.40 * gMisc.x);
                precise float t = fdiv(edge - gEdge.y, gCau.x);
                precise float core = exp(-(t * t));
                col = mix3(col, gHi.rgb, clamp(c * core * 0.36, 0.0, 0.42));
                precise float t2 = fdiv(edge - gCau.y, gCau.z);
                precise float fringe = exp(-(t2 * t2));
                col = mix3(col, gFringe.rgb, clamp(c * fringe * 0.24, 0.0, 0.30));
            }
            // Top-left: only a whisper of the same dispersion.
            precise float c_tl = corner_at(-nx, -ny);
            [branch] if (c_tl > 0.02) {
                precise float c = c_tl * fsqrt(c_tl) * (0.15 + 0.05 * gMisc.x);
                precise float t = fdiv(edge - gCau2.x, gCau2.y);
                precise float core = exp(-(t * t));
                col = mix3(col, gHi.rgb, clamp(c * core * 0.34, 0.0, 0.10));
                precise float t2 = fdiv(edge - gCau2.z, gCau2.w);
                precise float fringe = exp(-(t2 * t2));
                col = mix3(col, gFringe.rgb, clamp(c * fringe * 0.20, 0.0, 0.05));
            }
        }
    }

    // ---- accent glow wash (hover / drop)
    [branch] if (glow_on) {
        precise float t = 1.0 - clamp(fdiv(-d, gSdf.w), 0.0, 1.0);
        precise float gk = gGlow.a * (0.05 + 0.34 * t * t);
        col = mix3(col, gGlow.rgb, clamp(gk, 0.0, 0.6));
    }

    // Dither to kill banding in smooth gradients.
    precise float dith = (hash01(px + 7, py - 3) - 0.5) * (1.0 / 255.0);
    precise float cr8 = clamp(col.r + dith, 0.0, 1.0);
    precise float cg8 = clamp(col.g + dith, 0.0, 1.0);
    precise float cb8 = clamp(col.b + dith, 0.0, 1.0);

    // ---- de-bleed solve
    precise float surf_a = gMisc.y;
    precise float mr = cr8 * surf_a;
    precise float mg = cg8 * surf_a;
    precise float mb = cb8 * surf_a;
    precise float ma = surf_a;
    [branch] if (has_behind) {
        precise float a = clamp(surf_a, 0.0, 1.0);
        precise float dv;
        dv = clamp(behind.r, 0.0, 1.0);
        if (dv > cr8) {
            a = max(a, 1.0 - fdiv(cr8, dv));
        } else if (dv < 1.0) {
            a = max(a, fdiv(cr8 - dv, 1.0 - dv));
        }
        dv = clamp(behind.g, 0.0, 1.0);
        if (dv > cg8) {
            a = max(a, 1.0 - fdiv(cg8, dv));
        } else if (dv < 1.0) {
            a = max(a, fdiv(cg8 - dv, 1.0 - dv));
        }
        dv = clamp(behind.b, 0.0, 1.0);
        if (dv > cb8) {
            a = max(a, 1.0 - fdiv(cb8, dv));
        } else if (dv < 1.0) {
            a = max(a, fdiv(cb8 - dv, 1.0 - dv));
        }
        // A hair of headroom so 8-bit rounding never clips.
        a = min(a + 0.002, 1.0);
        precise float bleed = 1.0 - a;
        mr = clamp(cr8 - bleed * behind.r, 0.0, a);
        mg = clamp(cg8 - bleed * behind.g, 0.0, a);
        mb = clamp(cb8 - bleed * behind.b, 0.0, a);
        ma = a;
    }

    [branch] if (d <= -0.5 || cov >= 0.999) {
        if (composite) {
            // Blend this glass body over the target (colour and alpha).
            precise float inv = 1.0 - ma;
            precise float3 o = float3(mr, mg, mb) * 255.0 + dst_lv * inv;
            precise float oa = ma * 255.0 + dst_a * inv;
            return q8lv(o, oa);
        }
        return q8(float3(mr, mg, mb), ma);
    }
    // Anti-aliased rim: glass over its own shadow. In composite mode the CPU
    // blends the colour over the target but overwrites the alpha with out_a.
    precise float ga = cov * ma;
    precise float bgk = 1.0 - cov;
    precise float out_a = ga + sh_a * bgk;
    precise float pr = mr * cov + sh_rgb.r * sh_a * bgk;
    precise float pg = mg * cov + sh_rgb.g * sh_a * bgk;
    precise float pb = mb * cov + sh_rgb.b * sh_a * bgk;
    if (composite) {
        precise float inv = 1.0 - out_a;
        precise float is = fdiv(inv, 255.0);
        pr += dst_lv.r * is;
        pg += dst_lv.g * is;
        pb += dst_lv.b * is;
    }
    return q8(float3(pr, pg, pb), out_a);
}

// ---------------------------------------------------------------------------
// Blur passes (twins of `downsample2`, `box_blur_h`, `box_blur_v`).
// All arithmetic is on the integer channel levels, exactly like the CPU.
// ---------------------------------------------------------------------------
float4 put8(int3 v) {
    // The quarter-level bias keeps every level clear of the float -> UNORM8
    // rounding boundary of the output merger.
    return float4((float3(v) + 0.25) * (1.0 / 255.0), 1.0);
}

// `(((s * inv + 32768) >> 16) as u32).min(255)`
int3 box_round(int3 s, int inv) {
    int3 q = (s * inv + 32768) >> 16;
    return int3(min(q.x, 255), min(q.y, 255), min(q.z, 255));
}

// `box_blur_h`: the direct sum over the clamped window equals the CPU
// sliding-window sum exactly.
float4 PSBoxH(float4 pos : SV_Position) : SV_Target0 {
    int2 p = int2(pos.xy);
    int last = (int) gBlurPass.x - 1;
    int r = (int) gBlurPass.z;
    int inv = (int) gBlurPass.w;
    int3 s = int3(0, 0, 0);
    [loop] for (int k = -r; k <= r; k++) {
        int x = clamp(p.x + k, 0, last);
        s += int3(lvl(tSrc.Load(int3(x, p.y, 0))));
    }
    return put8(box_round(s, inv));
}

// `box_blur_v`
float4 PSBoxV(float4 pos : SV_Position) : SV_Target0 {
    int2 p = int2(pos.xy);
    int last = (int) gBlurPass.y - 1;
    int r = (int) gBlurPass.z;
    int inv = (int) gBlurPass.w;
    int3 s = int3(0, 0, 0);
    [loop] for (int k = -r; k <= r; k++) {
        int y = clamp(p.y + k, 0, last);
        s += int3(lvl(tSrc.Load(int3(p.x, y, 0))));
    }
    return put8(box_round(s, inv));
}

// `downsample2`: 2x2 box average with integer rounding.
float4 PSDown(float4 pos : SV_Position) : SV_Target0 {
    int2 p = int2(pos.xy);
    int w = (int) gBlurPass.x;
    int h = (int) gBlurPass.y;
    int y = 2 * p.y;
    int x0 = 2 * p.x;
    int x1 = min(x0 + 1, w - 1);
    bool has_r1 = y + 1 < h;
    int3 a = int3(lvl(tSrc.Load(int3(x0, y, 0))));
    int3 b = int3(lvl(tSrc.Load(int3(x1, y, 0))));
    int3 c;
    int3 d;
    [branch] if (has_r1) {
        c = int3(lvl(tSrc.Load(int3(x0, y + 1, 0))));
        d = int3(lvl(tSrc.Load(int3(x1, y + 1, 0))));
    } else {
        c = a;
        d = b;
    }
    int3 v;
    [branch] if (has_r1) {
        v = (a + b + c + d + 2) >> 2;
    } else {
        v = (a + b + 1) >> 1;
    }
    return put8(v);
}
