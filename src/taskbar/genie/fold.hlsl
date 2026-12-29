// A single full-screen triangle. Coordinates stay in physical pixels.
cbuffer Frame : register(b0) {
    float4 icon;
    float4 windowRect;
    float t;
    float sheet;
    float visibility;
    float padding;
};
Texture2D image : register(t0);
SamplerState filtered : register(s0);

float4 vertex(uint id : SV_VertexID) : SV_Position {
    return float4(id == 2 ? 3 : -1, id == 1 ? 3 : -1, 0, 1);
}

float4 tap(float2 pos) {
    // Same stagger as the original live preview, evaluated without rounding.
    float top = lerp(icon.y, windowRect.y, smoothstep(0, .87, t));
    float bottom = lerp(icon.w, windowRect.w, smoothstep(.25, 1, t));
    float v = (pos.y - top) / max(1., bottom - top);
    float fan = smoothstep(0., .58, t - .42 * smoothstep(0., 1., v));
    float2 edges = lerp(icon.xz, windowRect.xz, fan);
    float u = (pos.x - edges.x) / max(1., edges.y - edges.x);
    float2 uv = float2(u, v);
    // Screen-space distance avoids an unstable UV derivative at the narrow end.
    float2 side = float2(pos.x - edges.x, edges.y - pos.x);
    float2 scale = sqrt(1. + ddy(edges) * ddy(edges));
    float2 across = smoothstep(-1.15, 1.15, side / scale);
    float cap = smoothstep(-1.15, 1.15, min(pos.y - top, bottom - pos.y));
    float coverage = across.x * across.y * cap;
    float3 rgb = image.SampleGrad(filtered, uv, ddx(uv), ddy(uv)).rgb;
    float opacity = smoothstep(0., .2, t);
    if (sheet > .5) {
        rgb = float3(1., 1., 1.);
        opacity = .49 * smoothstep(0., 1./6., t) * (1. - smoothstep(.42, 1., t));
    }
    float a = coverage * opacity * visibility;
    return float4(rgb * a, a);
}

float4 pixel(float4 pos : SV_Position) : SV_Target {
    // Rotated grid: four distinct horizontal and vertical subpixel phases.
    return .25 * (tap(pos.xy + float2(-.375, -.125)) +
                  tap(pos.xy + float2( .125, -.375)) +
                  tap(pos.xy + float2( .375,  .125)) +
                  tap(pos.xy + float2(-.125,  .375)));
}
