/* Base64 with the RFC 4648 section 4 alphabet and = padding. */
#include "work.h"

static const char ALPHABET[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

size_t base64_encode(const unsigned char *data, size_t size, char *out) {
    size_t n = 0;
    for (size_t i = 0; i < size; i += 3) {
        uint32_t group = (uint32_t)data[i] << 16;
        if (i + 1 < size)
            group |= (uint32_t)data[i + 1] << 8;
        if (i + 2 < size)
            group |= data[i + 2];
        out[n++] = ALPHABET[group >> 18 & 63];
        out[n++] = ALPHABET[group >> 12 & 63];
        out[n++] = i + 1 < size ? ALPHABET[group >> 6 & 63] : '=';
        out[n++] = i + 2 < size ? ALPHABET[group & 63] : '=';
    }
    return n;
}

static int value(char c) {
    if (c >= 'A' && c <= 'Z')
        return c - 'A';
    if (c >= 'a' && c <= 'z')
        return c - 'a' + 26;
    if (c >= '0' && c <= '9')
        return c - '0' + 52;
    if (c == '+')
        return 62;
    if (c == '/')
        return 63;
    return -1;
}

long base64_decode(const char *text, size_t size, unsigned char *out) {
    if (size % 4 != 0)
        return -1;
    long n = 0;
    for (size_t i = 0; i < size; i += 4) {
        int last = i + 4 == size;
        int pads = (text[i + 3] == '=') + (text[i + 2] == '=');
        if (pads && !last)
            return -1;
        if (text[i + 2] == '=' && text[i + 3] != '=')
            return -1;
        int v[4];
        for (int j = 0; j < 4 - pads; j++)
            if ((v[j] = value(text[i + j])) < 0)
                return -1;
        for (int j = 4 - pads; j < 4; j++)
            v[j] = 0;
        uint32_t group = (uint32_t)v[0] << 18 | (uint32_t)v[1] << 12 | (uint32_t)v[2] << 6 | (uint32_t)v[3];
        /* Canonical encodings leave the bits under the padding zero. */
        if ((pads == 1 && (group & 0xff)) || (pads == 2 && (group & 0xffff)))
            return -1;
        out[n++] = (unsigned char)(group >> 16);
        if (pads < 2)
            out[n++] = (unsigned char)(group >> 8);
        if (pads < 1)
            out[n++] = (unsigned char)group;
    }
    return n;
}
