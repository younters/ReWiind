// Sine and cosine as Rust's `f32::sin_cos` gets them: on Apple systems it calls the C library's
// function for both, which rounds differently from `sinf` and `cosf`.

#if defined(__APPLE__)

struct both { float sin, cos; };
struct both __sincosf_stret(float);

float alchemii_real_remote_sin(float angle) { return __sincosf_stret(angle).sin; }
float alchemii_real_remote_cos(float angle) { return __sincosf_stret(angle).cos; }

#elif !defined(__wasm__)

float sinf(float);
float cosf(float);

float alchemii_real_remote_sin(float angle) { return sinf(angle); }
float alchemii_real_remote_cos(float angle) { return cosf(angle); }

#endif
