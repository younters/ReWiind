/* The TLS of the phone listener (spec 06b section 5.3), with mbedTLS: a self-signed certificate for one
 * address, and the server's side of connections. No sockets here: the caller gives what came from the
 * peer and takes what is to go to it. A function that can fail returns a negative number or NULL. */
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/random.h>

#include "mbedtls/ecp.h"
#include "mbedtls/pk.h"
#include "mbedtls/ssl.h"
#include "mbedtls/x509_crt.h"
#include "psa/crypto.h"

static int system_random(void *unused, unsigned char *out, size_t length)
{
    (void) unused;
    while (length > 0) {
        size_t part = length < 256 ? length : 256;
        if (getentropy(out, part) != 0) {
            return -1;
        }
        out += part;
        length -= part;
    }
    return 0;
}

/* mbedTLS writes DER at the end of the buffer. */
static int to_front(unsigned char *buffer, size_t capacity, int length)
{
    if (length > 0) {
        memmove(buffer, buffer + capacity - (size_t) length, (size_t) length);
    }
    return length > 0 ? length : -1;
}

/* A certificate for `address` (4 or 16 bytes), its only subject alternative name, and its private key,
 * both DER. The times are YYYYMMDDHHMMSS in UTC. Returns the certificate's length in the low 16 bits and
 * the key's above. */
int alchemii_server_tls_certificate(const unsigned char *address, size_t address_length, const unsigned char *not_before, size_t before_length,
                                    const unsigned char *not_after, size_t after_length, unsigned char *certificate, size_t certificate_capacity,
                                    unsigned char *key_out, size_t key_capacity)
{
    char from[15] = { 0 }, until[15] = { 0 };
    unsigned char serial[16];
    mbedtls_pk_context key;
    mbedtls_x509write_cert writer;
    mbedtls_x509_san_list names;
    int result = -1, certificate_length = -1, key_length = -1;
    if (before_length != 14 || after_length != 14 || psa_crypto_init() != PSA_SUCCESS || system_random(NULL, serial, 16) != 0) {
        return -1;
    }
    memcpy(from, not_before, 14);
    memcpy(until, not_after, 14);
    /* Positive, and as short as its encoding has to be. */
    serial[0] = (unsigned char) ((serial[0] & 0x7f) | 0x40);
    mbedtls_pk_init(&key);
    mbedtls_x509write_crt_init(&writer);
    memset(&names, 0, sizeof(names));
    names.node.type = MBEDTLS_X509_SAN_IP_ADDRESS;
    names.node.san.unstructured_name.p = (unsigned char *) address;
    names.node.san.unstructured_name.len = address_length;
    mbedtls_x509write_crt_set_version(&writer, MBEDTLS_X509_CRT_VERSION_3);
    mbedtls_x509write_crt_set_md_alg(&writer, MBEDTLS_MD_SHA256);
    mbedtls_x509write_crt_set_subject_key(&writer, &key);
    mbedtls_x509write_crt_set_issuer_key(&writer, &key);
    if (mbedtls_pk_setup(&key, mbedtls_pk_info_from_type(MBEDTLS_PK_ECKEY)) == 0
        && mbedtls_ecp_gen_key(MBEDTLS_ECP_DP_SECP256R1, mbedtls_pk_ec(key), system_random, NULL) == 0
        && mbedtls_x509write_crt_set_subject_name(&writer, "CN=Alchemii phone remote") == 0
        && mbedtls_x509write_crt_set_issuer_name(&writer, "CN=Alchemii phone remote") == 0
        && mbedtls_x509write_crt_set_serial_raw(&writer, serial, sizeof(serial)) == 0
        && mbedtls_x509write_crt_set_validity(&writer, from, until) == 0
        && mbedtls_x509write_crt_set_subject_alternative_name(&writer, &names) == 0) {
        result = mbedtls_x509write_crt_der(&writer, certificate, certificate_capacity, system_random, NULL);
        certificate_length = to_front(certificate, certificate_capacity, result);
        key_length = to_front(key_out, key_capacity, mbedtls_pk_write_key_der(&key, key_out, key_capacity));
    }
    mbedtls_x509write_crt_free(&writer);
    mbedtls_pk_free(&key);
    return certificate_length > 0 && certificate_length < 0x8000 && key_length > 0 && key_length < 0x8000 ? key_length << 16 | certificate_length : -1;
}

struct server {
    mbedtls_ssl_config config;
    mbedtls_x509_crt certificate;
    mbedtls_pk_context key;
};

static const char *protocols[] = { "http/1.1", NULL };

/* What connections share: TLS 1.2 and 1.3, and HTTP/1.1 as the only protocol. It lasts as long as the
 * program. */
void *alchemii_server_tls_new(const unsigned char *certificate, size_t certificate_length, const unsigned char *key, size_t key_length)
{
    struct server *server = calloc(1, sizeof(*server));
    if (server == NULL || psa_crypto_init() != PSA_SUCCESS) {
        free(server);
        return NULL;
    }
    mbedtls_ssl_config_init(&server->config);
    mbedtls_x509_crt_init(&server->certificate);
    mbedtls_pk_init(&server->key);
    if (mbedtls_x509_crt_parse_der(&server->certificate, certificate, certificate_length) == 0
        && mbedtls_pk_parse_key(&server->key, key, key_length, NULL, 0, system_random, NULL) == 0
        && mbedtls_ssl_config_defaults(&server->config, MBEDTLS_SSL_IS_SERVER, MBEDTLS_SSL_TRANSPORT_STREAM, MBEDTLS_SSL_PRESET_DEFAULT) == 0
        && mbedtls_ssl_conf_own_cert(&server->config, &server->certificate, &server->key) == 0
        && mbedtls_ssl_conf_alpn_protocols(&server->config, protocols) == 0) {
        mbedtls_ssl_conf_rng(&server->config, system_random, NULL);
        mbedtls_ssl_conf_min_tls_version(&server->config, MBEDTLS_SSL_VERSION_TLS1_2);
        return server;
    }
    mbedtls_ssl_config_free(&server->config);
    mbedtls_x509_crt_free(&server->certificate);
    mbedtls_pk_free(&server->key);
    free(server);
    return NULL;
}

struct bytes {
    unsigned char *data;
    size_t start, end, capacity;
};

static int append(struct bytes *to, const unsigned char *data, size_t length)
{
    if (to->start == to->end) {
        to->start = to->end = 0;
    }
    if (to->capacity - to->end < length) {
        size_t capacity = (to->end + length) * 2;
        unsigned char *larger = realloc(to->data, capacity);
        if (larger == NULL) {
            return -1;
        }
        to->data = larger;
        to->capacity = capacity;
    }
    if (length > 0) {
        memcpy(to->data + to->end, data, length);
    }
    to->end += length;
    return 0;
}

static size_t take(struct bytes *from, unsigned char *out, size_t length)
{
    size_t held = from->end - from->start;
    if (length > held) {
        length = held;
    }
    if (length > 0) {
        memcpy(out, from->data + from->start, length);
    }
    from->start += length;
    return length;
}

struct connection {
    mbedtls_ssl_context tls;
    struct bytes from_peer, to_peer;
};

static int send_to_peer(void *io, const unsigned char *data, size_t length)
{
    return append(&((struct connection *) io)->to_peer, data, length) == 0 ? (int) length : MBEDTLS_ERR_SSL_ALLOC_FAILED;
}

static int read_from_peer(void *io, unsigned char *data, size_t length)
{
    size_t count = take(&((struct connection *) io)->from_peer, data, length);
    return count > 0 ? (int) count : MBEDTLS_ERR_SSL_WANT_READ;
}

void alchemii_server_tls_close(void *handle)
{
    struct connection *own = handle;
    if (own != NULL) {
        mbedtls_ssl_free(&own->tls);
        free(own->from_peer.data);
        free(own->to_peer.data);
        free(own);
    }
}

void *alchemii_server_tls_open(void *server)
{
    struct connection *own = calloc(1, sizeof(*own));
    if (own == NULL) {
        return NULL;
    }
    mbedtls_ssl_init(&own->tls);
    if (mbedtls_ssl_setup(&own->tls, &((struct server *) server)->config) != 0) {
        alchemii_server_tls_close(own);
        return NULL;
    }
    mbedtls_ssl_set_bio(&own->tls, own, send_to_peer, read_from_peer, NULL);
    return own;
}

/* Takes bytes that came from the peer. */
int alchemii_server_tls_feed(void *handle, const unsigned char *data, size_t length)
{
    return append(&((struct connection *) handle)->from_peer, data, length);
}

/* Bytes that are to go to the peer; 0 when there are none. */
int alchemii_server_tls_drain(void *handle, unsigned char *out, size_t length)
{
    return (int) take(&((struct connection *) handle)->to_peer, out, length);
}

/* The next data of the peer, after the handshake that comes first. -1: more bytes of the peer are
 * needed, -2: the peer ended the connection, -3: the connection failed. */
int alchemii_server_tls_read(void *handle, unsigned char *out, size_t length)
{
    int result = mbedtls_ssl_read(&((struct connection *) handle)->tls, out, length);
    switch (result) {
    case MBEDTLS_ERR_SSL_WANT_READ:
    case MBEDTLS_ERR_SSL_WANT_WRITE:
        return -1;
    case MBEDTLS_ERR_SSL_PEER_CLOSE_NOTIFY:
    case 0:
        return -2;
    default:
        return result > 0 ? result : -3;
    }
}

/* Encrypts all of the data for the peer. */
int alchemii_server_tls_write(void *handle, const unsigned char *data, size_t length)
{
    while (length > 0) {
        int result = mbedtls_ssl_write(&((struct connection *) handle)->tls, data, length);
        if (result <= 0) {
            return -1;
        }
        data += result;
        length -= (size_t) result;
    }
    return 0;
}

/* Tells the peer that nothing more comes. */
void alchemii_server_tls_finish(void *handle)
{
    (void) mbedtls_ssl_close_notify(&((struct connection *) handle)->tls);
}
