// Keeps one thread at work for as many steps as a test asks, each step's input the last's output, so
// that no compiler or GPU can skip any or take them side by side.

struct Push {
    // Where the last step's output goes.
    uint* spun;
    uint turns;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

[shader("compute")]
[numthreads(1, 1, 1)]
void main() {
    uint word = 1;
    for (uint i = 0; i < push.turns; i++) {
        word ^= word << 13;
        word ^= word >> 17;
        word ^= word << 5;
    }
    *push.spun = word;
}
