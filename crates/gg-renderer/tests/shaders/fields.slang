// Parameters of every kind that the contract takes, one of each at least, for the check of fields'
// order and types. It draws each, so that slangc leaves none out.

struct Vertex {
    float3 position;
    float2 uv;
};

enum Kind {
    Flat,
    Lit,
};

struct Lamp {
    float3 color;
    float power;
};

struct Wrapped {
    float4 only;
};

struct Params {
    float4 baseColor;
    float speed;
    float cells;
    uint texture;
    uint packed;
    int offset;
    Kind kind;
    bool shown;
    float2 size;
    float3x3 turn;
    float3x4 place;
    float2 points[3];
    Lamp lamps[2];
    Lamp sun;
    float2 pad;
    Wrapped wrapped;
};

struct Push {
    float4x4 clip_from_world;
    Vertex* vertices;
    float4x4* transforms;
    uint2* ids;
    Params* params;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

struct Varyings {
    float4 position : SV_Position;
    float2 uv;
    nointerpolation uint instance;
    nointerpolation uint2 id;
};

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Vertex vertex = push.vertices[index];
    float4 world = mul(push.transforms[instance], float4(vertex.position, 1.0));
    Varyings out;
    out.position = mul(push.clip_from_world, world);
    out.uv = vertex.uv;
    out.instance = instance;
    out.id = push.ids[instance];
    return out;
}

struct Targets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
};

[shader("fragment")]
Targets fragment_main(Varyings input) {
    Params params = push.params[input.instance];
    float4 color = params.baseColor * params.speed + params.cells + params.wrapped.only;
    color.xyz += mul(params.turn, params.lamps[1].color * params.lamps[0].power);
    color.xyz += mul(params.place, color) + params.sun.color * params.sun.power;
    color.xy += params.size * params.points[2] + params.pad + input.uv;
    color += float(params.texture + params.packed) + float(params.offset);
    Targets out;
    out.color = params.shown && params.kind == Kind.Lit ? color : 0.0;
    out.id = input.id;
    return out;
}
