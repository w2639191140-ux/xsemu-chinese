cbuffer Batch : register(b0) {
    uint4 draws[12];
    uint draw_budget;
};
RWByteAddressBuffer src : register(u0);
RWByteAddressBuffer dst : register(u1);

[RootSignature("RootConstants(num32BitConstants=52, b0), UAV(u0), UAV(u1)")]
[numthreads(1, 1, 1)]
void main(uint3 id : SV_GroupID) {
    uint4 draw = draws[id.x];
    uint at = draw.x;
    uint out_at = draw.y;
    uint stride = draw.z;
    uint2 counts = src.Load2(at);
    if (counts.x != 0 && counts.y != 0) {
        if (counts.y > draw_budget / counts.x) {
            counts = uint2(0, 0);
        }
    }
    dst.Store2(out_at, counts);
    for (uint word = 8; word < stride; word += 4) {
        dst.Store(out_at + word, src.Load(at + word));
    }
    dst.Store(out_at + stride, 1);
}
