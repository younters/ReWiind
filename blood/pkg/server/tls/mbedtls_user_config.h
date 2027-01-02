/* What the phone listener and the connections between players change in mbedTLS's own configuration. */

/* Connections are served by several threads, which share the keys and the random numbers. */
#define MBEDTLS_THREADING_C
#define MBEDTLS_THREADING_PTHREAD

/* The program moves the bytes itself. */
#undef MBEDTLS_NET_C

/* libdatachannel's source names its types, although nothing here uses them. */
#define MBEDTLS_SSL_DTLS_SRTP
