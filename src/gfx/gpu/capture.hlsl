// GPU twin of `glass/unblend.rs` plus the snapshot / consistency / change
// checks of `glass/worker.rs`, and the adaptive-ink samplers of `app.rs`.
// Pass order and the CPU-side decisions live in `gfx/gpu/capture.rs`.
//
// Conventions: plane textures hold straight (non-premultiplied) colour; the
// self layers are the presented premultiplied frames; the screen texture
// (t0) holds the desktop grab of the plane rectangle. Texel (x, y) of a
// plane is the pixel centre (x + 0.5, y + 0.5) — the same convention as the
// CPU pixel loops, so every index maps 1:1.

Texture2D<float4> tScreen : register(t0);
Texture2D<float4> tA : register(t1);
Texture2D<float4> tB : register(t2);
Texture2D<float4> tC : register(t3);
Texture2D<float4> tD : register(t4);
Texture2D<float4> tE : register(t5);
Texture2D<float4> tF : register(t6);

SamplerState sPoint : register(s0);
SamplerState sLinear : register(s1);

cbuffer CB : register(b0) {
    float4 gPlane;   // x, y, w, h — plane rect in virtual-screen px
    float4 gScreen;  // x, y — screen texture origin; zw — its size
    float4 gSelf0;   // x, y, w, h of the newest presented frame
    float4 gSelf1;
    float4 gSelf2;
    float4 gMisc;    // x: has_last_plane, y: plane tolerance (levels), z: stage, w: unused
    float4 gExtra;   // blur ratio k, blur width, blur height, unused
    float4 gInk;     // band rect in screen px: sx0, sy0, sx1, sy1
    float4 gInk2;    // band 2 rect (sx0, sy0, sx1, sy1)
    float4 gInk3;    // tint alpha, tint luma, second band valid, unused
    float4 gBlit;    // 1/dst width, 1/dst height, unused, unused
};

// Alpha at or above which a pixel of the self layer is an unrecoverable hole.
static const float HOLE_ALPHA = 0.985;

struct VsOut {
    float4 pos : SV_Position;
};

// Fullscreen triangle from the vertex id: no vertex buffer is needed.
VsOut VS(uint id : SV_VertexID) {
    VsOut o;
    float2 uv = float2(float((id << 1) & 2), float(id & 2));
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

// ---------------------------------------------------------------------------
// Un-blend: screen = self + desktop * (1 - a)  =>  desktop = (screen - self) / (1 - a)
// `sp` is a virtual-screen pixel; `rect` the frame's rectangle in the same
// coordinates. Returns est = (rgb, valid) and m = (opaque error, is opaque,
// checked, bad).
// ---------------------------------------------------------------------------
void unblendOne(int2 sp, float4 screen, float4 rect, Texture2D<float4> tSelf,
                out float4 est, out float4 m) {
    est = float4(screen.rgb, 1.0);
    m = float4(0.0, 0.0, 0.0, 0.0);
    int2 lp = sp - int2(rect.xy);
    if (rect.z <= 0.0 || rect.w <= 0.0 || lp.x < 0 || lp.y < 0 ||
        lp.x >= (int) rect.z || lp.y >= (int) rect.w) {
        return;
    }
    float4 c = tSelf.Load(int3(lp, 0));
    float a = c.a;
    float opaque = a >= (250.0 / 255.0) ? 1.0 : 0.0;
    // Stored in an RGBA16F target: quarter-scale keeps the per-pixel error
    // sum (<= 765) well inside half-float range before PSReduce folds a
    // 16x16 block (<= 256 * 191.25 = 48960 < 65504). The CPU side rescales
    // the reduced opaque-error stat by 4 in `Unblend::probe`.
    m.x = opaque * (abs(c.r - screen.r) + abs(c.g - screen.g) + abs(c.b - screen.b)) * 255.0 * 0.25;
    m.y = opaque;
    float checked = a >= (5.0 / 255.0) ? 1.0 : 0.0;
    m.z = checked;
    if (a >= HOLE_ALPHA) {
        // A solid UI pixel hides the desktop completely: a hole, filled later.
        est.a = 0.0;
    } else if (a >= 0.02) {
        float inv = 1.0 / (1.0 - a);
        float3 raw = (screen.rgb - c.rgb) * inv;
        // Consistency (`unblend_consistent`): what the screen shows on top of
        // the self pixel is the desktop attenuated by (1 - a), so the residual
        // must fit in [0, 255 - a] up to rounding (3 levels).
        float3 res = (screen.rgb - c.rgb) * 255.0;
        float bad = (any(res < -3.0) || any(res > 255.0 - a * 255.0 + 3.0)) ? 1.0 : 0.0;
        est.rgb = clamp(raw, 0.0, 1.0);
        est.a = 1.0 - bad;
        m.w = checked * bad;
    }
}

struct UnblendOut {
    float4 est0 : SV_Target0;
    float4 est1 : SV_Target1;
    float4 est2 : SV_Target2;
    float4 m0 : SV_Target3;
    float4 m1 : SV_Target4;
    float4 m2 : SV_Target5;
    float4 d : SV_Target6;
};

UnblendOut PSUnblend(float4 pos : SV_Position) {
    int2 size = int2(gPlane.zw);
    int2 sp = clamp(int2(pos.xy), int2(0, 0), size - 1);
    // The same pixel as a virtual-screen coordinate (what the frame rects use).
    int2 scp = sp + int2(gPlane.xy);
    int2 q = clamp(scp - int2(gScreen.xy), int2(0, 0), int2(gScreen.zw) - 1);
    float4 screen = tScreen.Load(int3(q, 0));
    float has = gMisc.x;
    float tol = gMisc.y;
    float4 last = tD.Load(int3(sp, 0)) * has;

    UnblendOut o;
    unblendOne(scp, screen, gSelf0, tA, o.est0, o.m0);
    unblendOne(scp, screen, gSelf1, tB, o.est1, o.m1);
    unblendOne(scp, screen, gSelf2, tC, o.est2, o.m2);

    // Change count against the last published plane (`plane_changed`). Holes
    // and inconsistent pixels carry no desktop information, so they never
    // count: otherwise our own glyphs would keep the pump alive forever.
    float3 dd = float3(
        any(abs(o.est0.rgb - last.rgb) * 255.0 > tol) ? o.est0.a : 0.0,
        any(abs(o.est1.rgb - last.rgb) * 255.0 > tol) ? o.est1.a : 0.0,
        any(abs(o.est2.rgb - last.rgb) * 255.0 > tol) ? o.est2.a : 0.0);
    o.d = float4(dd * has, 1.0);
    return o;
}

// ---------------------------------------------------------------------------
// Reductions. `PSReduce` folds BLOCK x BLOCK pixels into one texel,
// `PSReduceAll` folds a whole small texture into a single texel. The source
// size is carried in gPlane (full size) or gMisc.zw (small size).
// ---------------------------------------------------------------------------
static const int BLOCK = 16;

struct Sum4 {
    float4 s0 : SV_Target0;
    float4 s1 : SV_Target1;
    float4 s2 : SV_Target2;
    float4 s3 : SV_Target3;
};

Sum4 PSReduce(float4 pos : SV_Position) {
    int2 n = int2(gPlane.zw);
    int2 base = int2(pos.xy) * BLOCK;
    float4 s0 = 0.0;
    float4 s1 = 0.0;
    float4 s2 = 0.0;
    float4 s3 = 0.0;
    [loop] for (int j = 0; j < BLOCK; j++) {
        [loop] for (int i = 0; i < BLOCK; i++) {
            int2 q = base + int2(i, j);
            if (q.x < n.x && q.y < n.y) {
                s0 += tA.Load(int3(q, 0));
                s1 += tB.Load(int3(q, 0));
                s2 += tC.Load(int3(q, 0));
                s3 += tD.Load(int3(q, 0));
            }
        }
    }
    Sum4 o;
    o.s0 = s0;
    o.s1 = s1;
    o.s2 = s2;
    o.s3 = s3;
    return o;
}

Sum4 PSReduceAll(float4 pos : SV_Position) {
    int2 n = int2(gMisc.zw);
    float4 s0 = 0.0;
    float4 s1 = 0.0;
    float4 s2 = 0.0;
    float4 s3 = 0.0;
    [loop] for (int y = 0; y < n.y; y++) {
        [loop] for (int x = 0; x < n.x; x++) {
            s0 += tA.Load(int3(x, y, 0));
            s1 += tB.Load(int3(x, y, 0));
            s2 += tC.Load(int3(x, y, 0));
            s3 += tD.Load(int3(x, y, 0));
        }
    }
    Sum4 o;
    o.s0 = s0;
    o.s1 = s1;
    o.s2 = s2;
    o.s3 = s3;
    return o;
}

// Mean colour of the valid pixels of the chosen estimate (hole seeding fallback).
Sum4 PSAvg(float4 pos : SV_Position) {
    int2 n = int2(gPlane.zw);
    int2 base = int2(pos.xy) * BLOCK;
    float4 acc = 0.0;   // rgb sum, count
    [loop] for (int j = 0; j < BLOCK; j++) {
        [loop] for (int i = 0; i < BLOCK; i++) {
            int2 q = base + int2(i, j);
            if (q.x < n.x && q.y < n.y) {
                float4 c = tA.Load(int3(q, 0));
                acc += float4(c.rgb * c.a, c.a);
            }
        }
    }
    Sum4 o;
    o.s0 = acc;
    o.s1 = 0.0;
    o.s2 = 0.0;
    o.s3 = 0.0;
    return o;
}

float4 PSAvgAll(float4 pos : SV_Position) : SV_Target0 {
    int2 n = int2(gMisc.zw);
    float4 acc = 0.0;
    [loop] for (int y = 0; y < n.y; y++) {
        [loop] for (int x = 0; x < n.x; x++) {
            acc += tA.Load(int3(x, y, 0));
        }
    }
    return acc.a > 0.0 ? float4(acc.rgb / acc.a, 1.0) : float4(0.0, 0.0, 0.0, 1.0);
}

// ---------------------------------------------------------------------------
// Hole filling (`remove_self`): stage 0 seeds every hole from the nearest valid
// pixels of its row and column (inverse-distance weights), stages 1 and 2 are
// the 8-neighbour relaxation; stage 2 also writes the final 8-bit plane.
// ---------------------------------------------------------------------------
float4 PSFill(float4 pos : SV_Position) : SV_Target0 {
    int2 p = int2(pos.xy);
    int2 lim = int2(gPlane.zw) - 1;
    float4 cur = tA.Load(int3(clamp(p, int2(0, 0), lim), 0));
    float stage = gMisc.z;
    if (stage < 0.5) {
        if (cur.a > 0.0) {
            return cur;
        }
        float3 acc = 0.0;
        float wsum = 0.0;
        [loop] for (int x = p.x - 1; x >= 0; x--) {
            float4 c = tA.Load(int3(x, p.y, 0));
            if (c.a > 0.0) {
                float w = 1.0 / float(p.x - x);
                acc += c.rgb * w;
                wsum += w;
                break;
            }
        }
        [loop] for (int x = p.x + 1; x <= lim.x; x++) {
            float4 c = tA.Load(int3(x, p.y, 0));
            if (c.a > 0.0) {
                float w = 1.0 / float(x - p.x);
                acc += c.rgb * w;
                wsum += w;
                break;
            }
        }
        [loop] for (int y = p.y - 1; y >= 0; y--) {
            float4 c = tA.Load(int3(p.x, y, 0));
            if (c.a > 0.0) {
                float w = 1.0 / float(p.y - y);
                acc += c.rgb * w;
                wsum += w;
                break;
            }
        }
        [loop] for (int y = p.y + 1; y <= lim.y; y++) {
            float4 c = tA.Load(int3(p.x, y, 0));
            if (c.a > 0.0) {
                float w = 1.0 / float(y - p.y);
                acc += c.rgb * w;
                wsum += w;
                break;
            }
        }
        float3 col = wsum > 0.0 ? acc / wsum : tB.Load(int3(0, 0, 0)).rgb;
        return float4(col, 0.0);
    }
    if (cur.a > 0.0) {
        return stage > 1.5 ? float4(cur.rgb, 1.0) : cur;
    }
    float3 sum = 0.0;
    float cnt = 0.0;
    [unroll] for (int j = -1; j <= 1; j++) {
        [unroll] for (int i = -1; i <= 1; i++) {
            if (i == 0 && j == 0) {
                continue;
            }
            float3 c = tA.Load(int3(clamp(p + int2(i, j), int2(0, 0), lim), 0)).rgb;
            float w = (i == 0 || j == 0) ? 1.0 : 0.5;
            sum += c * w;
            cnt += w;
        }
    }
    return float4(sum / cnt, stage > 1.5 ? 1.0 : 0.0);
}

// ---------------------------------------------------------------------------
// Adaptive ink (`card_text_light` / `glass_text_light`): geometric-mean
// contrast of dark and white ink across a 7 x 7 sample grid of the blurred
// backdrop. Output: (k band 1, k band 2, 0, 0).
// ---------------------------------------------------------------------------
float3 sampleBilinear(float2 f) {
    // Twin of `glass::blur::sample_bilinear` on the blurred plane (tA).
    int2 n = int2(gExtra.yz);
    float2 fc = clamp(f, float2(0.0, 0.0), float2(n - 1));
    int2 p0 = int2(fc);
    int2 p1 = min(p0 + 1, n - 1);
    float2 t = fc - float2(p0);
    float w11 = t.x * t.y;
    float w10 = t.x - w11;
    float w01 = t.y - w11;
    float w00 = 1.0 - t.x - t.y + w11;
    return tA.Load(int3(p0, 0)).rgb * w00
         + tA.Load(int3(p1.x, p0.y, 0)).rgb * w10
         + tA.Load(int3(p0.x, p1.y, 0)).rgb * w01
         + tA.Load(int3(p1, 0)).rgb * w11;
}

float inkBand(float4 band) {
    float bk = gExtra.x;
    float2 b0 = (band.xy + 0.5) * bk - 0.5 - gPlane.xy * bk;
    float2 b1 = (band.zw + 0.5) * bk - 0.5 - gPlane.xy * bk;
    const float STEPS = 6.0;
    float tintA = gInk3.x;
    float tintLuma = gInk3.y;
    float sd = 0.0;
    float sw = 0.0;
    [loop] for (int iy = 0; iy <= 6; iy++) {
        [loop] for (int ix = 0; ix <= 6; ix++) {
            float2 f = lerp(b0, b1, float2(ix, iy) / STEPS);
            float3 c = sampleBilinear(f);
            float raw = dot(c, float3(0.299, 0.587, 0.114));
            float glass = saturate(raw * (1.0 - tintA) + tintLuma * tintA);
            float y = pow(glass, 2.2);
            float yDark = 0.018;
            float yWhite = pow(glass * 0.16 + 0.84, 2.2);
            sd += log((y + 0.05) / (yDark + 0.05));
            sw += log((yWhite + 0.05) / (y + 0.05));
        }
    }
    float n = (STEPS + 1.0) * (STEPS + 1.0);
    float ld = sd / n;
    float lw = sw / n;
    return saturate(0.5 + (lw - ld) / 0.06 * 0.5);
}

float4 PSInk(float4 pos : SV_Position) : SV_Target0 {
    float k0 = inkBand(gInk);
    float k1 = gInk3.z > 0.5 ? inkBand(gInk2) : 0.0;
    return float4(k0, k1, 0.0, 1.0);
}

// ---------------------------------------------------------------------------
// Blit / composite of a premultiplied layer (premultiplied blending is set by
// the pipeline when the caller wants "source over").
// ---------------------------------------------------------------------------
float4 PSBlit(float4 pos : SV_Position) : SV_Target0 {
    float2 uv = pos.xy * gBlit.xy;
    return tA.SampleLevel(sLinear, uv, 0);
}

// Packs the four one-pixel statistic targets (candidates 0..2, then the
// change counts) into one 1x4 texture, so a probe needs one readback only.
float4 PSStats(float4 pos : SV_Position) : SV_Target0 {
    int row = (int)pos.y;
    if (row <= 0) return tA.Load(int3(0, 0, 0));
    if (row == 1) return tB.Load(int3(0, 0, 0));
    if (row == 2) return tC.Load(int3(0, 0, 0));
    return tD.Load(int3(0, 0, 0));
}
