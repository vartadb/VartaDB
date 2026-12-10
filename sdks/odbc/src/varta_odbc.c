/*
 * VartaDB Native ODBC 3.x Driver (`libvartadb_odbc`).
 * Talks exclusively to VartaDB `/v1` HTTP JSON API over TLS 1.3 (`libcurl`).
 */

#include "varta_odbc.h"

#include <ctype.h>
#include <curl/curl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* -------------------------------------------------------------------------- */
/* Diagnostic & string utilities                                              */
/* -------------------------------------------------------------------------- */

typedef struct {
    char sqlstate[6];
    SQLINTEGER native_err;
    char message[512];
} VartaDiag;

static void diag_clear(VartaDiag *d) {
    d->sqlstate[0] = '\0';
    d->native_err = 0;
    d->message[0] = '\0';
}

static void diag_set(VartaDiag *d, const char *state, SQLINTEGER code, const char *msg) {
    snprintf(d->sqlstate, sizeof(d->sqlstate), "%s", state ? state : "HY000");
    d->native_err = code;
    snprintf(d->message, sizeof(d->message), "%s", msg ? msg : "unknown error");
}

static void str_copy_bounded(char *dst, size_t dst_cap, const char *src) {
    if (dst_cap == 0) return;
    if (!src) {
        dst[0] = '\0';
        return;
    }
    snprintf(dst, dst_cap, "%s", src);
}

static char *xstrdup(const char *s) {
    if (!s) return NULL;
    size_t len = strlen(s);
    char *p = malloc(len + 1);
    if (p) memcpy(p, s, len + 1);
    return p;
}

/* -------------------------------------------------------------------------- */
/* Bounded C11 JSON AST (RFC 8259)                                            */
/* -------------------------------------------------------------------------- */

typedef enum {
    J_NULL = 0,
    J_BOOL,
    J_NUMBER,
    J_STRING,
    J_ARRAY,
    J_OBJECT
} JsonKind;

typedef struct JsonVal JsonVal;

struct JsonVal {
    JsonKind kind;
    int bool_val;
    char *str_val; /* Used for J_STRING and exact text of J_NUMBER */
    JsonVal **items;
    char **keys;
    size_t len;
};

static void json_free(JsonVal *v) {
    if (!v) return;
    free(v->str_val);
    if (v->items) {
        for (size_t i = 0; i < v->len; i++) {
            json_free(v->items[i]);
            if (v->keys) free(v->keys[i]);
        }
        free(v->items);
        free(v->keys);
    }
    free(v);
}

typedef struct {
    const char *p;
    const char *end;
} JsonParser;

static void jp_skip_ws(JsonParser *jp) {
    while (jp->p < jp->end && (*jp->p == ' ' || *jp->p == '\t' || *jp->p == '\n' || *jp->p == '\r')) {
        jp->p++;
    }
}

static char *jp_parse_raw_string(JsonParser *jp) {
    if (jp->p >= jp->end || *jp->p != '"') return NULL;
    jp->p++;
    size_t cap = 64, len = 0;
    char *buf = malloc(cap);
    if (!buf) return NULL;

    while (jp->p < jp->end) {
        unsigned char c = (unsigned char)*jp->p++;
        if (c == '"') {
            buf[len] = '\0';
            return buf;
        }
        unsigned char out = c;
        if (c == '\\') {
            if (jp->p >= jp->end) { free(buf); return NULL; }
            char esc = *jp->p++;
            switch (esc) {
                case '"': case '\\': case '/': out = (unsigned char)esc; break;
                case 'b': out = '\b'; break;
                case 'f': out = '\f'; break;
                case 'n': out = '\n'; break;
                case 'r': out = '\r'; break;
                case 't': out = '\t'; break;
                default: free(buf); return NULL;
            }
        }
        if (len + 2 >= cap) {
            cap *= 2;
            char *nb = realloc(buf, cap);
            if (!nb) { free(buf); return NULL; }
            buf = nb;
        }
        buf[len++] = (char)out;
    }
    free(buf);
    return NULL;
}

static JsonVal *jp_parse_val(JsonParser *jp, int depth);

static JsonVal *jp_parse_val(JsonParser *jp, int depth) {
    if (depth > VARTA_ODBC_MAX_JSON_DEPTH) return NULL;
    jp_skip_ws(jp);
    if (jp->p >= jp->end) return NULL;

    char c = *jp->p;
    JsonVal *v = calloc(1, sizeof(JsonVal));
    if (!v) return NULL;

    if (c == 'n' && jp->end - jp->p >= 4 && memcmp(jp->p, "null", 4) == 0) {
        jp->p += 4;
        v->kind = J_NULL;
        return v;
    }
    if (c == 't' && jp->end - jp->p >= 4 && memcmp(jp->p, "true", 4) == 0) {
        jp->p += 4;
        v->kind = J_BOOL;
        v->bool_val = 1;
        return v;
    }
    if (c == 'f' && jp->end - jp->p >= 5 && memcmp(jp->p, "false", 5) == 0) {
        jp->p += 5;
        v->kind = J_BOOL;
        v->bool_val = 0;
        return v;
    }
    if (c == '"') {
        v->kind = J_STRING;
        v->str_val = jp_parse_raw_string(jp);
        if (!v->str_val) { free(v); return NULL; }
        return v;
    }
    if (c == '[') {
        jp->p++;
        v->kind = J_ARRAY;
        jp_skip_ws(jp);
        if (jp->p < jp->end && *jp->p == ']') { jp->p++; return v; }
        size_t cap = 8;
        v->items = malloc(cap * sizeof(JsonVal *));
        if (!v->items) { free(v); return NULL; }
        for (;;) {
            JsonVal *elem = jp_parse_val(jp, depth + 1);
            if (!elem) { json_free(v); return NULL; }
            if (v->len == cap) {
                cap *= 2;
                JsonVal **ni = realloc(v->items, cap * sizeof(JsonVal *));
                if (!ni) { json_free(elem); json_free(v); return NULL; }
                v->items = ni;
            }
            v->items[v->len++] = elem;
            jp_skip_ws(jp);
            if (jp->p >= jp->end) { json_free(v); return NULL; }
            if (*jp->p == ']') { jp->p++; return v; }
            if (*jp->p != ',') { json_free(v); return NULL; }
            jp->p++;
        }
    }
    if (c == '{') {
        jp->p++;
        v->kind = J_OBJECT;
        jp_skip_ws(jp);
        if (jp->p < jp->end && *jp->p == '}') { jp->p++; return v; }
        size_t cap = 8;
        v->items = malloc(cap * sizeof(JsonVal *));
        v->keys = malloc(cap * sizeof(char *));
        if (!v->items || !v->keys) { json_free(v); return NULL; }
        for (;;) {
            jp_skip_ws(jp);
            char *k = jp_parse_raw_string(jp);
            if (!k) { json_free(v); return NULL; }
            jp_skip_ws(jp);
            if (jp->p >= jp->end || *jp->p != ':') { free(k); json_free(v); return NULL; }
            jp->p++;
            JsonVal *val = jp_parse_val(jp, depth + 1);
            if (!val) { free(k); json_free(v); return NULL; }
            if (v->len == cap) {
                cap *= 2;
                JsonVal **ni = realloc(v->items, cap * sizeof(JsonVal *));
                char **nk = realloc(v->keys, cap * sizeof(char *));
                if (!ni || !nk) { free(k); json_free(val); json_free(v); return NULL; }
                v->items = ni;
                v->keys = nk;
            }
            v->keys[v->len] = k;
            v->items[v->len] = val;
            v->len++;
            jp_skip_ws(jp);
            if (jp->p >= jp->end) { json_free(v); return NULL; }
            if (*jp->p == '}') { jp->p++; return v; }
            if (*jp->p != ',') { json_free(v); return NULL; }
            jp->p++;
        }
    }
    if (c == '-' || isdigit((unsigned char)c)) {
        const char *start = jp->p;
        if (*jp->p == '-') jp->p++;
        while (jp->p < jp->end && isdigit((unsigned char)*jp->p)) jp->p++;
        if (jp->p < jp->end && *jp->p == '.') {
            jp->p++;
            while (jp->p < jp->end && isdigit((unsigned char)*jp->p)) jp->p++;
        }
        if (jp->p < jp->end && (*jp->p == 'e' || *jp->p == 'E')) {
            jp->p++;
            if (jp->p < jp->end && (*jp->p == '+' || *jp->p == '-')) jp->p++;
            while (jp->p < jp->end && isdigit((unsigned char)*jp->p)) jp->p++;
        }
        size_t nlen = (size_t)(jp->p - start);
        v->kind = J_NUMBER;
        v->str_val = malloc(nlen + 1);
        if (!v->str_val) { free(v); return NULL; }
        memcpy(v->str_val, start, nlen);
        v->str_val[nlen] = '\0';
        return v;
    }

    free(v);
    return NULL;
}

static JsonVal *json_parse(const char *raw, size_t len) {
    JsonParser jp = { raw, raw + len };
    JsonVal *v = jp_parse_val(&jp, 0);
    if (!v) return NULL;
    jp_skip_ws(&jp);
    if (jp.p != jp.end) { json_free(v); return NULL; }
    return v;
}

static const JsonVal *json_obj_get(const JsonVal *obj, const char *key) {
    if (!obj || obj->kind != J_OBJECT) return NULL;
    for (size_t i = 0; i < obj->len; i++) {
        if (strcmp(obj->keys[i], key) == 0) return obj->items[i];
    }
    return NULL;
}

typedef struct {
    char *buf;
    size_t len;
    size_t cap;
} StrBuf;

static int sb_append_n(StrBuf *sb, const char *s, size_t n) {
    if (sb->len + n + 1 > sb->cap) {
        size_t ncap = sb->cap == 0 ? 256 : sb->cap;
        while (ncap < sb->len + n + 1) ncap *= 2;
        char *nb = realloc(sb->buf, ncap);
        if (!nb) return 0;
        sb->buf = nb;
        sb->cap = ncap;
    }
    memcpy(sb->buf + sb->len, s, n);
    sb->len += n;
    sb->buf[sb->len] = '\0';
    return 1;
}

static int sb_append(StrBuf *sb, const char *s) {
    return sb_append_n(sb, s, strlen(s));
}

static int sb_append_json_str(StrBuf *sb, const char *s) {
    if (!sb_append(sb, "\"")) return 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        unsigned char c = *p;
        if (c == '"') { if (!sb_append(sb, "\\\"")) return 0; }
        else if (c == '\\') { if (!sb_append(sb, "\\\\")) return 0; }
        else if (c == '\n') { if (!sb_append(sb, "\\n")) return 0; }
        else if (c == '\r') { if (!sb_append(sb, "\\r")) return 0; }
        else if (c == '\t') { if (!sb_append(sb, "\\t")) return 0; }
        else if (c < 0x20) {
            char esc[8];
            snprintf(esc, sizeof(esc), "\\u%04x", (unsigned int)c);
            if (!sb_append(sb, esc)) return 0;
        } else {
            if (!sb_append_n(sb, (const char *)&c, 1)) return 0;
        }
    }
    return sb_append(sb, "\"");
}

/* -------------------------------------------------------------------------- */
/* ODBC Handles: Env, Dbc, Stmt                                               */
/* -------------------------------------------------------------------------- */

typedef struct {
    SQLINTEGER odbc_version;
    VartaDiag diag;
} VartaEnv;

typedef struct {
    VartaEnv *env;
    char base_url[256];
    char database[128];
    char ca_cert[512];
    char language[16];
    char token[512];
    char active_txn_id[128];
    long timeout_ms;
    int autocommit;
    int connected;
    VartaDiag diag;
} VartaDbc;

typedef struct {
    VartaDbc *dbc;
    char *prepared_sql;
    JsonVal *result_doc;
    const JsonVal *rows_arr;
    char **col_names;
    size_t col_count;
    SQLLEN row_count;
    SQLULEN cursor;
    int executed;
    VartaDiag diag;
} VartaStmt;

/* -------------------------------------------------------------------------- */
/* HTTP / TLS Transport via libcurl                                           */
/* -------------------------------------------------------------------------- */

typedef struct {
    char *data;
    size_t len;
    size_t cap;
    int overflow;
} CurlBuf;

static size_t curl_write_cb(void *ptr, size_t size, size_t nmemb, void *userdata) {
    size_t n = size * nmemb;
    CurlBuf *cb = (CurlBuf *)userdata;
    if (cb->len + n > VARTA_ODBC_MAX_RESPONSE_BYTES) {
        cb->overflow = 1;
        return 0;
    }
    if (cb->len + n + 1 > cb->cap) {
        size_t ncap = cb->cap == 0 ? 4096 : cb->cap;
        while (ncap < cb->len + n + 1) ncap *= 2;
        char *nb = realloc(cb->data, ncap);
        if (!nb) return 0;
        cb->data = nb;
        cb->cap = ncap;
    }
    memcpy(cb->data + cb->len, ptr, n);
    cb->len += n;
    cb->data[cb->len] = '\0';
    return n;
}

static int is_loopback_url(const char *url) {
    return strncmp(url, "http://127.0.0.1", 16) == 0 ||
           strncmp(url, "http://localhost", 16) == 0 ||
           strncmp(url, "http://[::1]", 12) == 0;
}

static SQLRETURN http_request(
    VartaDbc *dbc,
    VartaDiag *diag,
    const char *method,
    const char *path,
    const char *json_body,
    int require_auth,
    JsonVal **out_json
) {
    if (out_json) *out_json = NULL;
    if (require_auth && dbc->token[0] == '\0') {
        diag_set(diag, "28000", 401, "Client is not authenticated");
        return SQL_ERROR;
    }

    CURL *curl = curl_easy_init();
    if (!curl) {
        diag_set(diag, "HY000", -1, "Failed to initialize libcurl");
        return SQL_ERROR;
    }

    char full_url[800];
    snprintf(full_url, sizeof(full_url), "%s%s", dbc->base_url, path);

    CurlBuf resp = {0};
    struct curl_slist *hdrs = NULL;
    hdrs = curl_slist_append(hdrs, "Accept: application/json");
    if (json_body) {
        hdrs = curl_slist_append(hdrs, "Content-Type: application/json");
    }
    if (require_auth) {
        char auth_hdr[600];
        snprintf(auth_hdr, sizeof(auth_hdr), "Authorization: Bearer %s", dbc->token);
        hdrs = curl_slist_append(hdrs, auth_hdr);
    }
    if (dbc->database[0] != '\0' && strcmp(dbc->database, "default") != 0) {
        char db_hdr[192];
        snprintf(db_hdr, sizeof(db_hdr), "X-Varta-Database: %s", dbc->database);
        hdrs = curl_slist_append(hdrs, db_hdr);
    }

    curl_easy_setopt(curl, CURLOPT_URL, full_url);
    curl_easy_setopt(curl, CURLOPT_CUSTOMREQUEST, method);
    curl_easy_setopt(curl, CURLOPT_HTTPHEADER, hdrs);
    curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, curl_write_cb);
    curl_easy_setopt(curl, CURLOPT_WRITEDATA, &resp);
    curl_easy_setopt(curl, CURLOPT_TIMEOUT_MS, dbc->timeout_ms > 0 ? dbc->timeout_ms : 30000L);
    curl_easy_setopt(curl, CURLOPT_SSL_VERIFYPEER, 1L);
    curl_easy_setopt(curl, CURLOPT_SSL_VERIFYHOST, 2L);
#ifdef CURL_SSLVERSION_TLSv1_3
    curl_easy_setopt(curl, CURLOPT_SSLVERSION, CURL_SSLVERSION_TLSv1_3);
#endif
    if (dbc->ca_cert[0] != '\0') {
        curl_easy_setopt(curl, CURLOPT_CAINFO, dbc->ca_cert);
    }
    if (json_body) {
        curl_easy_setopt(curl, CURLOPT_POSTFIELDS, json_body);
    } else if (strcmp(method, "POST") == 0) {
        curl_easy_setopt(curl, CURLOPT_POSTFIELDS, "");
    }

    CURLcode rc = curl_easy_perform(curl);
    long status = 0;
    curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &status);
    curl_slist_free_all(hdrs);
    curl_easy_cleanup(curl);

    if (rc != CURLE_OK) {
        free(resp.data);
        if (rc == CURLE_OPERATION_TIMEDOUT) {
            diag_set(diag, "HYT00", (SQLINTEGER)rc, curl_easy_strerror(rc));
        } else {
            diag_set(diag, "08S01", (SQLINTEGER)rc, curl_easy_strerror(rc));
        }
        return SQL_ERROR;
    }
    if (resp.overflow) {
        free(resp.data);
        diag_set(diag, "HY000", -1, "Response exceeded VARTA_ODBC_MAX_RESPONSE_BYTES");
        return SQL_ERROR;
    }

    JsonVal *parsed = (resp.data && resp.len > 0) ? json_parse(resp.data, resp.len) : NULL;
    if (status < 200 || status >= 300) {
        const JsonVal *code_v = json_obj_get(parsed, "code");
        const JsonVal *msg_v = json_obj_get(parsed, "message");
        const char *state = "HY000";
        if (code_v && code_v->kind == J_STRING) {
            if (strcmp(code_v->str_val, "UNAUTHENTICATED") == 0 || strcmp(code_v->str_val, "FORBIDDEN") == 0) state = "28000";
            else if (strcmp(code_v->str_val, "INVALID_QUERY") == 0) state = "42000";
            else if (strcmp(code_v->str_val, "NOT_FOUND") == 0) state = "42S02";
        }
        const char *msg = (msg_v && msg_v->kind == J_STRING) ? msg_v->str_val : (resp.data ? resp.data : "HTTP error");
        diag_set(diag, state, (SQLINTEGER)status, msg);
        json_free(parsed);
        free(resp.data);
        return SQL_ERROR;
    }

    free(resp.data);
    if (out_json) {
        *out_json = parsed;
    } else {
        json_free(parsed);
    }
    return SQL_SUCCESS;
}

/* -------------------------------------------------------------------------- */
/* Statement Helpers                                                          */
/* -------------------------------------------------------------------------- */

static void stmt_reset_results(VartaStmt *st) {
    if (st->col_names) {
        for (size_t i = 0; i < st->col_count; i++) free(st->col_names[i]);
        free(st->col_names);
        st->col_names = NULL;
    }
    json_free(st->result_doc);
    st->result_doc = NULL;
    st->rows_arr = NULL;
    st->col_count = 0;
    st->row_count = -1;
    st->cursor = 0;
    st->executed = 0;
}

static SQLRETURN stmt_execute_sql(VartaStmt *st, const char *sql) {
    stmt_reset_results(st);
    diag_clear(&st->diag);
    if (!sql || sql[0] == '\0') {
        diag_set(&st->diag, "42000", -1, "Empty query");
        return SQL_ERROR;
    }

    VartaDbc *dbc = st->dbc;
    if (!dbc->autocommit && dbc->active_txn_id[0] == '\0') {
        JsonVal *tx_resp = NULL;
        if (http_request(dbc, &st->diag, "POST", "/v1/transactions", NULL, 1, &tx_resp) != SQL_SUCCESS) {
            return SQL_ERROR;
        }
        const JsonVal *tid = json_obj_get(tx_resp, "transaction_id");
        if (!tid || tid->kind != J_STRING) {
            json_free(tx_resp);
            diag_set(&st->diag, "HY000", -1, "Missing transaction_id");
            return SQL_ERROR;
        }
        str_copy_bounded(dbc->active_txn_id, sizeof(dbc->active_txn_id), tid->str_val);
        json_free(tx_resp);
    }

    StrBuf sb = {0};
    sb_append(&sb, "{\"vql\":");
    sb_append_json_str(&sb, sql);
    sb_append(&sb, ",\"params\":{},\"language\":");
    sb_append_json_str(&sb, dbc->language[0] ? dbc->language : "sql");
    sb_append(&sb, "}");

    char path[256];
    if (!dbc->autocommit && dbc->active_txn_id[0] != '\0') {
        snprintf(path, sizeof(path), "/v1/transactions/%s/query", dbc->active_txn_id);
    } else {
        snprintf(path, sizeof(path), "/v1/query");
    }

    JsonVal *qresp = NULL;
    SQLRETURN rc = http_request(dbc, &st->diag, "POST", path, sb.buf, 1, &qresp);
    free(sb.buf);
    if (rc != SQL_SUCCESS) return rc;

    st->result_doc = qresp;
    st->executed = 1;

    const JsonVal *kind_v = json_obj_get(qresp, "kind");
    if (kind_v && kind_v->kind == J_STRING && strcmp(kind_v->str_val, "rows") == 0) {
        const JsonVal *rows = json_obj_get(qresp, "rows");
        st->rows_arr = (rows && rows->kind == J_ARRAY) ? rows : NULL;
        st->row_count = st->rows_arr ? (SQLLEN)st->rows_arr->len : 0;

        /* Collect unique column names preserving encounter order. */
        size_t cap = 8;
        st->col_names = calloc(cap, sizeof(char *));
        if (st->rows_arr && st->col_names) {
            for (size_t r = 0; r < st->rows_arr->len; r++) {
                const JsonVal *row = st->rows_arr->items[r];
                if (!row || row->kind != J_OBJECT) continue;
                for (size_t k = 0; k < row->len; k++) {
                    int exists = 0;
                    for (size_t c = 0; c < st->col_count; c++) {
                        if (strcmp(st->col_names[c], row->keys[k]) == 0) { exists = 1; break; }
                    }
                    if (!exists) {
                        if (st->col_count == cap) {
                            cap *= 2;
                            char **nc = realloc(st->col_names, cap * sizeof(char *));
                            if (!nc) break;
                            st->col_names = nc;
                        }
                        st->col_names[st->col_count++] = xstrdup(row->keys[k]);
                    }
                }
            }
        }
    } else if (kind_v && kind_v->kind == J_STRING && strcmp(kind_v->str_val, "mutated") == 0) {
        const JsonVal *aff = json_obj_get(qresp, "affected");
        st->row_count = (aff && aff->kind == J_NUMBER) ? (SQLLEN)atoll(aff->str_val) : 0;
    } else {
        st->row_count = 0;
    }
    return SQL_SUCCESS;
}

/* -------------------------------------------------------------------------- */
/* ODBC 3.x Exported Entry Points                                             */
/* -------------------------------------------------------------------------- */

SQLRETURN SQL_API SQLAllocHandle(SQLSMALLINT HandleType, SQLHANDLE InputHandle, SQLHANDLE *OutputHandle) {
    if (!OutputHandle) return SQL_ERROR;
    *OutputHandle = SQL_NULL_HANDLE;

    if (HandleType == SQL_HANDLE_ENV) {
        VartaEnv *env = calloc(1, sizeof(VartaEnv));
        if (!env) return SQL_ERROR;
        env->odbc_version = SQL_OV_ODBC3;
        *OutputHandle = (SQLHANDLE)env;
        return SQL_SUCCESS;
    }
    if (HandleType == SQL_HANDLE_DBC) {
        if (!InputHandle) return SQL_INVALID_HANDLE;
        VartaDbc *dbc = calloc(1, sizeof(VartaDbc));
        if (!dbc) return SQL_ERROR;
        dbc->env = (VartaEnv *)InputHandle;
        dbc->timeout_ms = 30000L;
        dbc->autocommit = 1;
        str_copy_bounded(dbc->database, sizeof(dbc->database), "default");
        str_copy_bounded(dbc->language, sizeof(dbc->language), "sql");
        *OutputHandle = (SQLHANDLE)dbc;
        return SQL_SUCCESS;
    }
    if (HandleType == SQL_HANDLE_STMT) {
        if (!InputHandle) return SQL_INVALID_HANDLE;
        VartaStmt *st = calloc(1, sizeof(VartaStmt));
        if (!st) return SQL_ERROR;
        st->dbc = (VartaDbc *)InputHandle;
        st->row_count = -1;
        *OutputHandle = (SQLHANDLE)st;
        return SQL_SUCCESS;
    }
    return SQL_ERROR;
}

SQLRETURN SQL_API SQLFreeHandle(SQLSMALLINT HandleType, SQLHANDLE Handle) {
    if (!Handle) return SQL_INVALID_HANDLE;
    if (HandleType == SQL_HANDLE_STMT) {
        VartaStmt *st = (VartaStmt *)Handle;
        stmt_reset_results(st);
        free(st->prepared_sql);
        free(st);
        return SQL_SUCCESS;
    }
    if (HandleType == SQL_HANDLE_DBC) {
        VartaDbc *dbc = (VartaDbc *)Handle;
        if (dbc->connected) SQLDisconnect((SQLHDBC)dbc);
        free(dbc);
        return SQL_SUCCESS;
    }
    if (HandleType == SQL_HANDLE_ENV) {
        free(Handle);
        return SQL_SUCCESS;
    }
    return SQL_ERROR;
}

SQLRETURN SQL_API SQLSetEnvAttr(SQLHENV EnvironmentHandle, SQLINTEGER Attribute, SQLPOINTER Value, SQLINTEGER StringLength) {
    (void)StringLength;
    VartaEnv *env = (VartaEnv *)EnvironmentHandle;
    if (!env) return SQL_INVALID_HANDLE;
    if (Attribute == SQL_ATTR_ODBC_VERSION) {
        env->odbc_version = (SQLINTEGER)(SQLULEN)Value;
        return SQL_SUCCESS;
    }
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLGetDiagRec(
    SQLSMALLINT HandleType,
    SQLHANDLE Handle,
    SQLSMALLINT RecNumber,
    SQLCHAR *Sqlstate,
    SQLINTEGER *NativeError,
    SQLCHAR *MessageText,
    SQLSMALLINT BufferLength,
    SQLSMALLINT *TextLength
) {
    if (!Handle) return SQL_INVALID_HANDLE;
    if (RecNumber != 1) return SQL_NO_DATA;

    const VartaDiag *d = NULL;
    if (HandleType == SQL_HANDLE_ENV) d = &((VartaEnv *)Handle)->diag;
    else if (HandleType == SQL_HANDLE_DBC) d = &((VartaDbc *)Handle)->diag;
    else if (HandleType == SQL_HANDLE_STMT) d = &((VartaStmt *)Handle)->diag;
    else return SQL_INVALID_HANDLE;

    if (d->sqlstate[0] == '\0') return SQL_NO_DATA;
    if (Sqlstate) memcpy(Sqlstate, d->sqlstate, 6);
    if (NativeError) *NativeError = d->native_err;
    if (TextLength) *TextLength = (SQLSMALLINT)strlen(d->message);
    if (MessageText && BufferLength > 0) {
        snprintf((char *)MessageText, (size_t)BufferLength, "%s", d->message);
    }
    return SQL_SUCCESS;
}

static void conn_parse_kv(const char *conn_str, const char *key, char *out, size_t cap) {
    out[0] = '\0';
    size_t klen = strlen(key);
    const char *p = conn_str;
    while (p && *p) {
        while (*p == ';' || *p == ' ') p++;
        const char *semi = strchr(p, ';');
        size_t item_len = semi ? (size_t)(semi - p) : strlen(p);
        const char *eq = memchr(p, '=', item_len);
        if (eq && (size_t)(eq - p) == klen && strncasecmp(p, key, klen) == 0) {
            size_t vlen = item_len - klen - 1;
            if (vlen >= cap) vlen = cap - 1;
            memcpy(out, eq + 1, vlen);
            out[vlen] = '\0';
            return;
        }
        p = semi ? semi + 1 : NULL;
    }
}

SQLRETURN SQL_API SQLDriverConnect(
    SQLHDBC ConnectionHandle,
    SQLHWND WindowHandle,
    SQLCHAR *InConnectionString,
    SQLSMALLINT StringLength1,
    SQLCHAR *OutConnectionString,
    SQLSMALLINT BufferLength,
    SQLSMALLINT *StringLength2Ptr,
    SQLUSMALLINT DriverCompletion
) {
    (void)WindowHandle;
    (void)StringLength1;
    (void)DriverCompletion;
    VartaDbc *dbc = (VartaDbc *)ConnectionHandle;
    if (!dbc) return SQL_INVALID_HANDLE;
    diag_clear(&dbc->diag);

    const char *cs = (const char *)InConnectionString;
    if (!cs) {
        diag_set(&dbc->diag, "08001", -1, "Missing connection string");
        return SQL_ERROR;
    }

    char server[256], host[192], port[16], user[128], pass[128], db[128], ca[512], lang[16], tout[32];
    conn_parse_kv(cs, "Server", server, sizeof(server));
    conn_parse_kv(cs, "Host", host, sizeof(host));
    conn_parse_kv(cs, "Port", port, sizeof(port));
    conn_parse_kv(cs, "UID", user, sizeof(user));
    if (user[0] == '\0') conn_parse_kv(cs, "Username", user, sizeof(user));
    conn_parse_kv(cs, "PWD", pass, sizeof(pass));
    if (pass[0] == '\0') conn_parse_kv(cs, "Password", pass, sizeof(pass));
    conn_parse_kv(cs, "Database", db, sizeof(db));
    conn_parse_kv(cs, "CaCert", ca, sizeof(ca));
    conn_parse_kv(cs, "Language", lang, sizeof(lang));
    conn_parse_kv(cs, "TimeoutMs", tout, sizeof(tout));

    if (server[0] != '\0') {
        if (strncmp(server, "https://", 8) == 0 || strncmp(server, "http://", 7) == 0) {
            str_copy_bounded(dbc->base_url, sizeof(dbc->base_url), server);
        } else {
            snprintf(dbc->base_url, sizeof(dbc->base_url), "https://%s:%s", server, port[0] ? port : "7443");
        }
    } else if (host[0] != '\0') {
        snprintf(dbc->base_url, sizeof(dbc->base_url), "https://%s:%s", host, port[0] ? port : "7443");
    } else {
        diag_set(&dbc->diag, "08001", -1, "Missing Server or Host in connection string");
        return SQL_ERROR;
    }

    size_t ulen = strlen(dbc->base_url);
    while (ulen > 0 && dbc->base_url[ulen - 1] == '/') dbc->base_url[--ulen] = '\0';

    if (strncmp(dbc->base_url, "http://", 7) == 0 && !is_loopback_url(dbc->base_url)) {
        diag_set(&dbc->diag, "08001", -1, "Plaintext http prohibited for non-loopback VartaDB hosts");
        return SQL_ERROR;
    }
    if (db[0] != '\0') str_copy_bounded(dbc->database, sizeof(dbc->database), db);
    if (ca[0] != '\0') str_copy_bounded(dbc->ca_cert, sizeof(dbc->ca_cert), ca);
    if (lang[0] != '\0') str_copy_bounded(dbc->language, sizeof(dbc->language), lang);
    if (tout[0] != '\0') dbc->timeout_ms = atol(tout);

    if (user[0] != '\0') {
        StrBuf sb = {0};
        sb_append(&sb, "{\"username\":");
        sb_append_json_str(&sb, user);
        sb_append(&sb, ",\"password\":");
        sb_append_json_str(&sb, pass);
        sb_append(&sb, "}");
        JsonVal *login_resp = NULL;
        SQLRETURN rc = http_request(dbc, &dbc->diag, "POST", "/v1/auth/login", sb.buf, 0, &login_resp);
        free(sb.buf);
        if (rc != SQL_SUCCESS) return rc;
        const JsonVal *tok = json_obj_get(login_resp, "token");
        if (!tok || tok->kind != J_STRING) {
            json_free(login_resp);
            diag_set(&dbc->diag, "28000", -1, "Login response missing token");
            return SQL_ERROR;
        }
        str_copy_bounded(dbc->token, sizeof(dbc->token), tok->str_val);
        json_free(login_resp);
    }

    dbc->connected = 1;
    if (OutConnectionString && BufferLength > 0) {
        snprintf((char *)OutConnectionString, (size_t)BufferLength, "%s", cs);
    }
    if (StringLength2Ptr) *StringLength2Ptr = (SQLSMALLINT)strlen(cs);
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLConnect(
    SQLHDBC ConnectionHandle,
    SQLCHAR *ServerName, SQLSMALLINT NameLength1,
    SQLCHAR *UserName, SQLSMALLINT NameLength2,
    SQLCHAR *Authentication, SQLSMALLINT NameLength3
) {
    (void)NameLength1;
    (void)NameLength2;
    (void)NameLength3;
    char cs[512];
    snprintf(cs, sizeof(cs), "Server=%s;UID=%s;PWD=%s;",
             ServerName ? (const char *)ServerName : "",
             UserName ? (const char *)UserName : "",
             Authentication ? (const char *)Authentication : "");
    return SQLDriverConnect(ConnectionHandle, NULL, (SQLCHAR *)cs, SQL_NTS, NULL, 0, NULL, SQL_DRIVER_NOPROMPT);
}

SQLRETURN SQL_API SQLDisconnect(SQLHDBC ConnectionHandle) {
    VartaDbc *dbc = (VartaDbc *)ConnectionHandle;
    if (!dbc) return SQL_INVALID_HANDLE;
    if (dbc->active_txn_id[0] != '\0') {
        char path[200];
        snprintf(path, sizeof(path), "/v1/transactions/%s/rollback", dbc->active_txn_id);
        (void)http_request(dbc, &dbc->diag, "POST", path, NULL, 1, NULL);
        dbc->active_txn_id[0] = '\0';
    }
    if (dbc->token[0] != '\0') {
        (void)http_request(dbc, &dbc->diag, "POST", "/v1/auth/logout", NULL, 1, NULL);
        dbc->token[0] = '\0';
    }
    dbc->connected = 0;
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLSetConnectAttr(SQLHDBC ConnectionHandle, SQLINTEGER Attribute, SQLPOINTER Value, SQLINTEGER StringLength) {
    (void)StringLength;
    VartaDbc *dbc = (VartaDbc *)ConnectionHandle;
    if (!dbc) return SQL_INVALID_HANDLE;
    if (Attribute == SQL_ATTR_AUTOCOMMIT) {
        int new_ac = ((SQLULEN)Value == SQL_AUTOCOMMIT_ON) ? 1 : 0;
        if (new_ac && !dbc->autocommit && dbc->active_txn_id[0] != '\0') {
            if (SQLEndTran(SQL_HANDLE_DBC, (SQLHANDLE)dbc, SQL_COMMIT) != SQL_SUCCESS) return SQL_ERROR;
        }
        dbc->autocommit = new_ac;
        return SQL_SUCCESS;
    }
    diag_set(&dbc->diag, "HYC00", -1, "Unsupported connection attribute");
    return SQL_ERROR;
}

SQLRETURN SQL_API SQLEndTran(SQLSMALLINT HandleType, SQLHANDLE Handle, SQLSMALLINT CompletionType) {
    if (HandleType != SQL_HANDLE_DBC) return SQL_ERROR;
    VartaDbc *dbc = (VartaDbc *)Handle;
    if (!dbc) return SQL_INVALID_HANDLE;
    if (dbc->active_txn_id[0] == '\0') return SQL_SUCCESS;

    char path[200];
    SQLRETURN rc;
    if (CompletionType == SQL_COMMIT) {
        snprintf(path, sizeof(path), "/v1/transactions/%s/commit", dbc->active_txn_id);
        rc = http_request(dbc, &dbc->diag, "POST", path, "{}", 1, NULL);
    } else if (CompletionType == SQL_ROLLBACK) {
        snprintf(path, sizeof(path), "/v1/transactions/%s/rollback", dbc->active_txn_id);
        rc = http_request(dbc, &dbc->diag, "POST", path, NULL, 1, NULL);
    } else {
        diag_set(&dbc->diag, "HY012", -1, "Invalid completion type");
        return SQL_ERROR;
    }
    dbc->active_txn_id[0] = '\0';
    return rc;
}

SQLRETURN SQL_API SQLGetInfo(
    SQLHDBC ConnectionHandle, SQLUSMALLINT InfoType,
    SQLPOINTER InfoValue, SQLSMALLINT BufferLength, SQLSMALLINT *StringLengthPtr
) {
    VartaDbc *dbc = (VartaDbc *)ConnectionHandle;
    if (!dbc) return SQL_INVALID_HANDLE;

    const char *str = NULL;
    if (InfoType == SQL_DBMS_NAME || InfoType == SQL_DRIVER_NAME) str = "VartaDB";
    else if (InfoType == SQL_DBMS_VER || InfoType == SQL_DRIVER_VER) str = VARTA_ODBC_VERSION;
    else if (InfoType == SQL_DATABASE_NAME) str = dbc->database;

    if (str) {
        if (StringLengthPtr) *StringLengthPtr = (SQLSMALLINT)strlen(str);
        if (InfoValue && BufferLength > 0) snprintf((char *)InfoValue, (size_t)BufferLength, "%s", str);
        return SQL_SUCCESS;
    }
    diag_set(&dbc->diag, "HYC00", -1, "Unsupported SQLGetInfo InfoType");
    return SQL_ERROR;
}

SQLRETURN SQL_API SQLExecDirect(SQLHSTMT StatementHandle, SQLCHAR *StatementText, SQLINTEGER TextLength) {
    (void)TextLength;
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    return stmt_execute_sql(st, (const char *)StatementText);
}

SQLRETURN SQL_API SQLPrepare(SQLHSTMT StatementHandle, SQLCHAR *StatementText, SQLINTEGER TextLength) {
    (void)TextLength;
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    free(st->prepared_sql);
    st->prepared_sql = xstrdup((const char *)StatementText);
    return st->prepared_sql ? SQL_SUCCESS : SQL_ERROR;
}

SQLRETURN SQL_API SQLExecute(SQLHSTMT StatementHandle) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    return stmt_execute_sql(st, st->prepared_sql);
}

SQLRETURN SQL_API SQLNumResultCols(SQLHSTMT StatementHandle, SQLSMALLINT *ColumnCountPtr) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st || !ColumnCountPtr) return SQL_INVALID_HANDLE;
    *ColumnCountPtr = (SQLSMALLINT)st->col_count;
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLRowCount(SQLHSTMT StatementHandle, SQLLEN *RowCountPtr) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st || !RowCountPtr) return SQL_INVALID_HANDLE;
    *RowCountPtr = st->row_count;
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLDescribeCol(
    SQLHSTMT StatementHandle, SQLUSMALLINT ColumnNumber,
    SQLCHAR *ColumnName, SQLSMALLINT BufferLength, SQLSMALLINT *NameLengthPtr,
    SQLSMALLINT *DataTypePtr, SQLULEN *ColumnSizePtr, SQLSMALLINT *DecimalDigitsPtr, SQLSMALLINT *NullablePtr
) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    if (ColumnNumber == 0 || ColumnNumber > st->col_count) return SQL_ERROR;

    const char *name = st->col_names[ColumnNumber - 1];
    if (NameLengthPtr) *NameLengthPtr = (SQLSMALLINT)strlen(name);
    if (ColumnName && BufferLength > 0) snprintf((char *)ColumnName, (size_t)BufferLength, "%s", name);
    if (DataTypePtr) *DataTypePtr = SQL_VARCHAR;
    if (ColumnSizePtr) *ColumnSizePtr = 65535;
    if (DecimalDigitsPtr) *DecimalDigitsPtr = 0;
    if (NullablePtr) *NullablePtr = SQL_NULLABLE;
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLFetch(SQLHSTMT StatementHandle) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    if (!st->rows_arr || st->cursor >= st->rows_arr->len) return SQL_NO_DATA;
    st->cursor++;
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLGetData(
    SQLHSTMT StatementHandle, SQLUSMALLINT ColumnNumber, SQLSMALLINT TargetType,
    SQLPOINTER TargetValuePtr, SQLLEN BufferLength, SQLLEN *StrLen_or_IndPtr
) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    if (!st->rows_arr || st->cursor == 0 || st->cursor > st->rows_arr->len ||
        ColumnNumber == 0 || ColumnNumber > st->col_count) {
        return SQL_ERROR;
    }

    const JsonVal *row = st->rows_arr->items[st->cursor - 1];
    const JsonVal *val = json_obj_get(row, st->col_names[ColumnNumber - 1]);
    if (!val || val->kind == J_NULL) {
        if (StrLen_or_IndPtr) *StrLen_or_IndPtr = SQL_NULL_DATA;
        return SQL_SUCCESS;
    }

    char tmp[64];
    const char *as_str = NULL;
    if (val->kind == J_STRING || val->kind == J_NUMBER) as_str = val->str_val;
    else if (val->kind == J_BOOL) as_str = val->bool_val ? "true" : "false";
    else { snprintf(tmp, sizeof(tmp), "[object]"); as_str = tmp; }

    if (TargetType == SQL_C_LONG || TargetType == SQL_C_SLONG) {
        SQLINTEGER iv = (SQLINTEGER)atoi(as_str);
        if (TargetValuePtr) *(SQLINTEGER *)TargetValuePtr = iv;
        if (StrLen_or_IndPtr) *StrLen_or_IndPtr = sizeof(SQLINTEGER);
        return SQL_SUCCESS;
    }
    if (TargetType == SQL_C_SBIGINT) {
        SQLBIGINT lv = (SQLBIGINT)atoll(as_str);
        if (TargetValuePtr) *(SQLBIGINT *)TargetValuePtr = lv;
        if (StrLen_or_IndPtr) *StrLen_or_IndPtr = sizeof(SQLBIGINT);
        return SQL_SUCCESS;
    }
    if (TargetType == SQL_C_DOUBLE) {
        SQLDOUBLE dv = strtod(as_str, NULL);
        if (TargetValuePtr) *(SQLDOUBLE *)TargetValuePtr = dv;
        if (StrLen_or_IndPtr) *StrLen_or_IndPtr = sizeof(SQLDOUBLE);
        return SQL_SUCCESS;
    }

    size_t slen = strlen(as_str);
    if (StrLen_or_IndPtr) *StrLen_or_IndPtr = (SQLLEN)slen;
    if (TargetValuePtr && BufferLength > 0) {
        snprintf((char *)TargetValuePtr, (size_t)BufferLength, "%s", as_str);
        if ((SQLLEN)slen >= BufferLength) return SQL_SUCCESS_WITH_INFO;
    }
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLCloseCursor(SQLHSTMT StatementHandle) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    stmt_reset_results(st);
    return SQL_SUCCESS;
}

SQLRETURN SQL_API SQLFreeStmt(SQLHSTMT StatementHandle, SQLUSMALLINT Option) {
    VartaStmt *st = (VartaStmt *)StatementHandle;
    if (!st) return SQL_INVALID_HANDLE;
    if (Option == SQL_DROP) return SQLFreeHandle(SQL_HANDLE_STMT, StatementHandle);
    if (Option == SQL_CLOSE) return SQLCloseCursor(StatementHandle);
    return SQL_SUCCESS;
}
