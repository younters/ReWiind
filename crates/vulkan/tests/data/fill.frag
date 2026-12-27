#version 450
layout(set = 0, binding = 0) uniform Params { uvec4 colour; uvec4 depth; } params;
layout(location = 0) out vec4 colour;
void main() {
    colour = uintBitsToFloat(params.colour);
    gl_FragDepth = uintBitsToFloat(params.depth.x);
}
