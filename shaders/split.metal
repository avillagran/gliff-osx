// AVC444 split and multi-monitor composite compute shaders for Apple Metal
// (exact MSL port of gliff-vk/shaders/split.comp and gliff-win/shaders/split.hlsl).
// One BGRA texture -> main NV12 (Y + even-position chroma) and aux NV12 (dropped chroma).
// BT.709 limited range, matching gliff-proto::color and gliff-proto::chroma::split_yuv444.

#include <metal_stdlib>
using namespace metal;

struct SplitParams {
    int width;
    int height;
    int has_aux;
    int _pad;
};

struct BlitParams {
    int dst_x;
    int dst_y;
    int dst_w;
    int dst_h;
};

inline float luma(float3 c)     { return (16.0  + 0.1826 * c.r + 0.6142 * c.g + 0.0620 * c.b) / 255.0; }
inline float chroma_u(float3 c) { return (128.0 - 0.1006 * c.r - 0.3386 * c.g + 0.4392 * c.b) / 255.0; }
inline float chroma_v(float3 c) { return (128.0 + 0.4392 * c.r - 0.3989 * c.g - 0.0403 * c.b) / 255.0; }

inline float3 sample_px(texture2d<float, access::sample> src, int x, int y, int width, int height) {
    constexpr sampler lin(address::clamp_to_edge, filter::linear);
    uint src_w = src.get_width();
    uint src_h = src.get_height();
    float2 uv = (float2(clamp(x, 0, width - 1), clamp(y, 0, height - 1)) + 0.5) / float2(width, height);
    // Match split.comp: crop odd source dimensions to even before sampling.
    uint even_w = src_w & ~1u;
    uint even_h = src_h & ~1u;
    uv *= float2(even_w, even_h) / float2(src_w, src_h);
    // MTLPixelFormatBGRA8Unorm already swizzles .rgb to (R, G, B).
    return src.sample(lin, uv).rgb * 255.0;
}

kernel void split_avc444(
    texture2d<float, access::sample> src     [[texture(0)]],
    texture2d<float, access::write>  main_y  [[texture(1)]],
    texture2d<float, access::write>  main_uv [[texture(2)]],
    texture2d<float, access::write>  aux_y   [[texture(3)]],
    texture2d<float, access::write>  aux_uv  [[texture(4)]],
    constant SplitParams& params             [[buffer(0)]],
    uint2 tid                                [[thread_position_in_grid]])
{
    int bx = int(tid.x);
    int by = int(tid.y);
    int x = 2 * bx;
    int y = 2 * by;
    if (x >= params.width || y >= params.height) {
        return;
    }

    float3 c00 = sample_px(src, x,     y,     params.width, params.height);
    float3 c10 = sample_px(src, x + 1, y,     params.width, params.height);
    float3 c01 = sample_px(src, x,     y + 1, params.width, params.height);
    float3 c11 = sample_px(src, x + 1, y + 1, params.width, params.height);

    main_y.write(float4(luma(c00), 0.0, 0.0, 1.0), uint2(x,     y));
    main_y.write(float4(luma(c10), 0.0, 0.0, 1.0), uint2(x + 1, y));
    main_y.write(float4(luma(c01), 0.0, 0.0, 1.0), uint2(x,     y + 1));
    main_y.write(float4(luma(c11), 0.0, 0.0, 1.0), uint2(x + 1, y + 1));
    main_uv.write(float4(chroma_u(c00), chroma_v(c00), 0.0, 1.0), uint2(bx, by));

    if (params.has_aux == 0) {
        return;
    }

    aux_uv.write(float4(chroma_u(c10), chroma_v(c10), 0.0, 1.0), uint2(bx, by));
    int half_h = params.height / 2;
    aux_y.write(float4(chroma_u(c01), 0.0, 0.0, 1.0), uint2(x,     by));
    aux_y.write(float4(chroma_u(c11), 0.0, 0.0, 1.0), uint2(x + 1, by));
    aux_y.write(float4(chroma_v(c01), 0.0, 0.0, 1.0), uint2(x,     half_h + by));
    aux_y.write(float4(chroma_v(c11), 0.0, 0.0, 1.0), uint2(x + 1, half_h + by));
}

// Blit and optionally scale one display texture into a sub-rectangle of the
// combined multi-monitor BGRA canvas (`all@mac`).
kernel void blit_composite(
    texture2d<float, access::sample> src [[texture(0)]],
    texture2d<float, access::write>  dst [[texture(1)]],
    constant BlitParams& params          [[buffer(0)]],
    uint2 tid                            [[thread_position_in_grid]])
{
    int lx = int(tid.x);
    int ly = int(tid.y);
    if (lx >= params.dst_w || ly >= params.dst_h) {
        return;
    }
    constexpr sampler lin(address::clamp_to_edge, filter::linear);
    float2 uv = (float2(lx, ly) + 0.5) / float2(params.dst_w, params.dst_h);
    float4 color = src.sample(lin, uv);
    dst.write(float4(color.rgb, 1.0), uint2(params.dst_x + lx, params.dst_y + ly));
}
