// B0480: one triangle over the whole target; the version header is prepended at runtime.
out vec2 vUv;
void main() {
  vec2 p = vec2(float((gl_VertexID & 1) * 4 - 1), float((gl_VertexID >> 1) * 4 - 1));
  vUv = vec2(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);  // uv (0,0) = image top-left, like the uploaded rows
  gl_Position = vec4(p, 0.0, 1.0);
}
