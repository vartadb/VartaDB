#include "vartadb.h"

#include <curl/curl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VARTA_MAX_RESP_BYTES (16U * 1024U * 1024U)

struct VartaClient {
    char base_url[256];
    char ca_cert[512];
    char database[128];
    char token[512];
    long timeout_ms;
};

typedef struct {
    char *buf;
    size_t len;
    size_t cap;
    int overflow;
} DynBuf;

static int db_append_n(DynBuf *b, const char *s, size_t n) {
    if (b->len + n + 1 > b->cap) {
        size_t ncap = b->cap == 0 ? 512 : b->cap;
        while (ncap < b->len + n + 1) ncap *= 2;
        char *nb = realloc(b->buf, ncap);
        if (!nb) return 0;
        b->buf = nb;
        b->cap = ncap;
    }
    memcpy(b->buf + b->len, s, n);
    b->len += n;
    b->buf[b->len] = '\0';
    return 1;
}

static int db_append(DynBuf *b, const char *s) {
    return db_append_n(b, s, strlen(s));
}

static int db_append_json_str(DynBuf *b, const char *s) {
    if (!db_append(b, "\"")) return 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        unsigned char c = *p;
        if (c == '"') { if (!db_append(b, "\\\"")) return 0; }
        else if (c == '\\') { if (!db_append(b, "\\\\")) return 0; }
        else if (c == '\n') { if (!db_append(b, "\\n")) return 0; }
        else if (c == '\r') { if (!db_append(b, "\\r")) return 0; }
        else if (c == '\t') { if (!db_append(b, "\\t")) return 0; }
        else if (c < 0x20) {
            char esc[8];
            snprintf(esc, sizeof(esc), "\\u%04x", (unsigned int)c);
            if (!db_append(b, esc)) return 0;
        } else {
            if (!db_append_n(b, (const char *)&c, 1)) return 0;
        }
    }
    return db_append(b, "\"");
}

static size_t write_cb(void *ptr, size_t size, size_t nmemb, void *userdata) {
    size_t n = size * nmemb;
    DynBuf *b = (DynBuf *)userdata;
    if (b->len + n > VARTA_MAX_RESP_BYTES) {
        b->overflow = 1;
        return 0;
    }
    return db_append_n(b, (const char *)ptr, n) ? n : 0;
}

static int extract_json_str_field(const char *json, const char *field, char *out, size_t out_cap) {
    out[0] = '\0';
    if (!json) return 0;
    char needle[128];
    snprintf(needle, sizeof(needle), "\"%s\"", field);
    const char *p = strstr(json, needle);
    if (!p) return 0;
    p += strlen(needle);
    while (*p == ' ' || *p == '\t' || *p == ':') p++;
    if (*p != '"') return 0;
    p++;
    size_t i = 0;
    while (*p && *p != '"' && i + 1 < out_cap) {
        if (*p == '\\' && p[1]) {
            p++;
        }
        out[i++] = *p++;
    }
    out[i] = '\0';
    return 1;
}

static int is_loopback_http(const char *url) {
    return strncmp(url, "http://127.0.0.1", 16) == 0 ||
           strncmp(url, "http://localhost", 16) == 0 ||
           strncmp(url, "http://[::1]", 12) == 0;
}

VartaClient *varta_client_new(const char *base_url, const char *ca_cert_path, long timeout_ms) {
    if (!base_url || base_url[0] == '\0') return NULL;
    if (strncmp(base_url, "http://", 7) == 0 && !is_loopback_http(base_url)) {
        return NULL;
    }
    if (strncmp(base_url, "https://", 8) != 0 && strncmp(base_url, "http://", 7) != 0) {
        return NULL;
    }

    VartaClient *c = calloc(1, sizeof(VartaClient));
    if (!c) return NULL;
    snprintf(c->base_url, sizeof(c->base_url), "%s", base_url);
    size_t ulen = strlen(c->base_url);
    while (ulen > 0 && c->base_url[ulen - 1] == '/') c->base_url[--ulen] = '\0';
    if (ca_cert_path) snprintf(c->ca_cert, sizeof(c->ca_cert), "%s", ca_cert_path);
    snprintf(c->database, sizeof(c->database), "default");
    c->timeout_ms = timeout_ms > 0 ? timeout_ms : 30000L;
    return c;
}

void varta_client_free(VartaClient *client) {
    free(client);
}

void varta_client_set_database(VartaClient *client, const char *database) {
    if (!client) return;
    snprintf(client->database, sizeof(client->database), "%s", database ? database : "default");
}

const char *varta_client_token(const VartaClient *client) {
    return client ? client->token : NULL;
}

void varta_result_free(VartaResult *res) {
    if (!res) return;
    free(res->body_json);
    res->body_json = NULL;
    res->body_len = 0;
}

static VartaResult perform_http(
    VartaClient *client,
    const char *method,
    const char *path,
    const char *json_body,
    int require_auth
) {
    VartaResult res;
    memset(&res, 0, sizeof(res));
    if (!client) {
        snprintf(res.code, sizeof(res.code), "INVALID_QUERY");
        snprintf(res.message, sizeof(res.message), "null client");
        return res;
    }
    if (require_auth && client->token[0] == '\0') {
        snprintf(res.code, sizeof(res.code), "UNAUTHENTICATED");
        snprintf(res.message, sizeof(res.message), "client is not logged in");
        return res;
    }

    CURL *curl = curl_easy_init();
    if (!curl) {
        snprintf(res.code, sizeof(res.code), "STORAGE_ERROR");
        snprintf(res.message, sizeof(res.message), "curl_easy_init failed");
        return res;
    }

    char full_url[800];
    snprintf(full_url, sizeof(full_url), "%s%s", client->base_url, path);

    DynBuf resp = {0};
    struct curl_slist *hdrs = NULL;
    hdrs = curl_slist_append(hdrs, "Accept: application/json");
    if (json_body) hdrs = curl_slist_append(hdrs, "Content-Type: application/json");
    if (require_auth) {
        char auth_hdr[600];
        snprintf(auth_hdr, sizeof(auth_hdr), "Authorization: Bearer %s", client->token);
        hdrs = curl_slist_append(hdrs, auth_hdr);
    }
    if (client->database[0] != '\0' && strcmp(client->database, "default") != 0) {
        char db_hdr[192];
        snprintf(db_hdr, sizeof(db_hdr), "X-Varta-Database: %s", client->database);
        hdrs = curl_slist_append(hdrs, db_hdr);
    }

    curl_easy_setopt(curl, CURLOPT_URL, full_url);
    curl_easy_setopt(curl, CURLOPT_CUSTOMREQUEST, method);
    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, hdrs);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, write_cb);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, &resp);
    curl_easy_setopt(curl, CURLOPT_TIMEOUT_MS, client->timeout_ms);
    curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 1L);
    curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 2L);
#ifdef CURL_SSLVERSION_TLSv1_3
    curl_easy_setopt(curl, CURLOPT_SSLVERSION, CURL_SSLVERSION_TLSv1_3);
#endif
    if (client->ca_cert[0] != '\0') {
        curl_easy_setopt(curl, CURLOPT_CAINFO, client->ca_cert);
    }
    if (json_body) {
        curl_easy_setopt(curl, CURLOPT_POSTFIELDS, json_body);
    } else if (strcmp(method, "POST") == 0) {
        curl_easy_setopt(curl, CURLOPT_POSTFIELDS, "");
    }

    CURLcode rc = curl_easy_perform(curl);
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &res.http_status);
    curl_slist_free_all(hdrs);
    curl_easy_cleanup(curl);

    if (rc != CURLE_OK) {
        free(resp.buf);
        snprintf(res.code, sizeof(res.code), "%s", rc == CURLE_OPERATION_TIMEDOUT ? "DEADLINE_EXCEEDED" : "STORAGE_ERROR");
        snprintf(res.message, sizeof(res.message), "%s", curl_easy_strerror(rc));
        return res;
    }
    if (resp.overflow) {
        free(resp.buf);
        snprintf(res.code, sizeof(res.code), "RESOURCE_LIMIT");
        snprintf(res.message, sizeof(res.message), "response exceeded 16 MiB cap");
        return res;
    }

    if (res.http_status < 200 || res.http_status >= 300) {
        if (!extract_json_str_field(resp.buf, "code", res.code, sizeof(res.code))) {
            snprintf(res.code, sizeof(res.code), "INTERNAL");
        }
        if (!extract_json_str_field(resp.buf, "message", res.message, sizeof(res.message))) {
            snprintf(res.message, sizeof(res.message), "%s", resp.buf ? resp.buf : "HTTP error");
        }
        extract_json_str_field(resp.buf, "request_id", res.request_id, sizeof(res.request_id));
        res.body_json = resp.buf;
        res.body_len = resp.len;
        return res;
    }

    res.ok = 1;
    res.body_json = resp.buf;
    res.body_len = resp.len;
    return res;
}

VartaResult varta_client_health(VartaClient *client) {
    return perform_http(client, "GET", "/v1/health", NULL, 0);
}

VartaResult varta_client_capabilities(VartaClient *client) {
    return perform_http(client, "GET", "/v1/capabilities", NULL, 0);
}

VartaResult varta_client_login(VartaClient *client, const char *username, const char *password) {
    DynBuf sb = {0};
    db_append(&sb, "{\"username\":");
    db_append_json_str(&sb, username ? username : "");
    db_append(&sb, ",\"password\":");
    db_append_json_str(&sb, password ? password : "");
    db_append(&sb, "}");
    VartaResult res = perform_http(client, "POST", "/v1/auth/login", sb.buf, 0);
    free(sb.buf);
    if (res.ok && res.body_json) {
        if (!extract_json_str_field(res.body_json, "token", client->token, sizeof(client->token))) {
            res.ok = 0;
            snprintf(res.code, sizeof(res.code), "INTERNAL");
            snprintf(res.message, sizeof(res.message), "login response missing token");
        }
    }
    return res;
}

VartaResult varta_client_logout(VartaClient *client) {
    VartaResult res = perform_http(client, "POST", "/v1/auth/logout", NULL, 1);
    if (res.ok && client) {
        client->token[0] = '\0';
    }
    return res;
}

static VartaResult run_query(
    VartaClient *client,
    const char *path,
    const char *statement,
    const char *params_json,
    const char *language
) {
    const char *lang = (language && language[0]) ? language : "vartaql";
    if (strcmp(lang, "vartaql") != 0 && strcmp(lang, "sql") != 0) {
        VartaResult err;
        memset(&err, 0, sizeof(err));
        snprintf(err.code, sizeof(err.code), "INVALID_QUERY");
        snprintf(err.message, sizeof(err.message), "unsupported language '%s'", lang);
        return err;
    }

    DynBuf sb = {0};
    db_append(&sb, "{\"vql\":");
    db_append_json_str(&sb, statement ? statement : "");
    db_append(&sb, ",\"params\":");
    db_append(&sb, (params_json && params_json[0]) ? params_json : "{}");
    db_append(&sb, ",\"language\":");
    db_append_json_str(&sb, lang);
    db_append(&sb, "}");

    VartaResult res = perform_http(client, "POST", path, sb.buf, 1);
    free(sb.buf);
    return res;
}

VartaResult varta_client_query(VartaClient *client, const char *statement, const char *params_json, const char *language) {
    return run_query(client, "/v1/query", statement, params_json, language);
}

VartaResult varta_client_begin_txn(VartaClient *client, char *out_txn_id, size_t out_txn_cap) {
    VartaResult res = perform_http(client, "POST", "/v1/transactions", NULL, 1);
    if (res.ok && out_txn_id && out_txn_cap > 0) {
        if (!extract_json_str_field(res.body_json, "transaction_id", out_txn_id, out_txn_cap)) {
            res.ok = 0;
            snprintf(res.code, sizeof(res.code), "INTERNAL");
            snprintf(res.message, sizeof(res.message), "missing transaction_id");
        }
    }
    return res;
}

VartaResult varta_client_txn_query(
    VartaClient *client, const char *txn_id, const char *statement, const char *params_json, const char *language
) {
    char path[256];
    snprintf(path, sizeof(path), "/v1/transactions/%s/query", txn_id ? txn_id : "");
    return run_query(client, path, statement, params_json, language);
}

VartaResult varta_client_commit_txn(VartaClient *client, const char *txn_id, const char *request_id) {
    char path[256];
    snprintf(path, sizeof(path), "/v1/transactions/%s/commit", txn_id ? txn_id : "");
    DynBuf sb = {0};
    if (request_id && request_id[0]) {
        db_append(&sb, "{\"request_id\":");
        db_append_json_str(&sb, request_id);
        db_append(&sb, "}");
    } else {
        db_append(&sb, "{}");
    }
    VartaResult res = perform_http(client, "POST", path, sb.buf, 1);
    free(sb.buf);
    return res;
}

VartaResult varta_client_rollback_txn(VartaClient *client, const char *txn_id) {
    char path[256];
    snprintf(path, sizeof(path), "/v1/transactions/%s/rollback", txn_id ? txn_id : "");
    return perform_http(client, "POST", path, NULL, 1);
}

VartaResult varta_client_cdc_since(VartaClient *client, uint64_t after_seq, int limit) {
    char path[128];
    snprintf(path, sizeof(path), "/v1/cdc?after_seq=%llu&limit=%d", (unsigned long long)after_seq, limit);
    return perform_http(client, "GET", path, NULL, 1);
}

VartaResult varta_client_list_databases(VartaClient *client) {
    return perform_http(client, "GET", "/v1/databases", NULL, 1);
}
