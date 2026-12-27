/* What the phone listener changes in mbedTLS's own configuration. */

/* Connections are served by several threads, which share the keys and the random numbers. */
#define MBEDTLS_THREADING_C
#define MBEDTLS_THREADING_PTHREAD

/* The program moves the bytes itself. */
#undef MBEDTLS_NET_C
