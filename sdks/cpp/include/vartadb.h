#ifndef VARTADB_H
#define VARTADB_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VartaClient VartaClient;

typedef struct {
    int ok;
    long http_status;
    char code[64];
    char message[512];
    char request_id[128];
    char *body_json;
    size_t body_len;
} VartaResult;

VartaClient *varta_client_new(const char *base_url, const char *ca_cert_path, long timeout_ms);
void varta_client_free(VartaClient *client);

void varta_client_set_database(VartaClient *client, const char *database);
const char *varta_client_token(const VartaClient *client);

VartaResult varta_client_health(VartaClient *client);
VartaResult varta_client_capabilities(VartaClient *client);
VartaResult varta_client_login(VartaClient *client, const char *username, const char *password);
VartaResult varta_client_logout(VartaClient *client);
VartaResult varta_client_query(
    VartaClient *client,
    const char *statement,
    const char *params_json,
    const char *language
);
VartaResult varta_client_begin_txn(VartaClient *client, char *out_txn_id, size_t out_txn_cap);
VartaResult varta_client_txn_query(
    VartaClient *client,
    const char *txn_id,
    const char *statement,
    const char *params_json,
    const char *language
);
VartaResult varta_client_commit_txn(VartaClient *client, const char *txn_id, const char *request_id);
VartaResult varta_client_rollback_txn(VartaClient *client, const char *txn_id);
VartaResult varta_client_cdc_since(VartaClient *client, uint64_t after_seq, int limit);
VartaResult varta_client_list_databases(VartaClient *client);

void varta_result_free(VartaResult *res);

#ifdef __cplusplus
}
#endif

#endif /* VARTADB_H */
