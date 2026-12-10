#pragma once

#include "vartadb.h"

#include <cstdint>
#include <memory>
#include <stdexcept>
#include <string>
#include <utility>

namespace vartadb {

class Error : public std::runtime_error {
public:
    Error(std::string code, std::string message, std::string request_id = "", long http_status = 0)
        : std::runtime_error("VartaError(" + code + "): " + message),
          code_(std::move(code)),
          message_(std::move(message)),
          request_id_(std::move(request_id)),
          http_status_(http_status) {}

    const std::string &code() const noexcept { return code_; }
    const std::string &message() const noexcept { return message_; }
    const std::string &request_id() const noexcept { return request_id_; }
    long http_status() const noexcept { return http_status_; }

private:
    std::string code_;
    std::string message_;
    std::string request_id_;
    long http_status_;
};

class Client;

class Transaction {
public:
    Transaction(Client &client, std::string txn_id)
        : client_(client), txn_id_(std::move(txn_id)), closed_(false) {}

    ~Transaction();
    Transaction(const Transaction &) = delete;
    Transaction &operator=(const Transaction &) = delete;

    const std::string &id() const noexcept { return txn_id_; }

    std::string query(
        const std::string &statement,
        const std::string &params_json = "{}",
        const std::string &language = "vartaql"
    );

    std::string commit(const std::string &request_id = "");
    void rollback();

private:
    Client &client_;
    std::string txn_id_;
    bool closed_;
};

class Client {
public:
    explicit Client(
        const std::string &base_url,
        const std::string &ca_cert_path = "",
        long timeout_ms = 30000
    ) : raw_(varta_client_new(
                 base_url.c_str(),
                 ca_cert_path.empty() ? nullptr : ca_cert_path.c_str(),
                 timeout_ms),
             varta_client_free) {
        if (!raw_) {
            throw Error("08001", "Failed to initialize VartaClient (invalid URL or non-loopback plaintext)");
        }
    }

    void set_database(const std::string &db) { varta_client_set_database(raw_.get(), db.c_str()); }
    std::string token() const {
        const char *t = varta_client_token(raw_.get());
        return t ? std::string(t) : std::string();
    }

    std::string health() { return unwrap(varta_client_health(raw_.get())); }
    std::string capabilities() { return unwrap(varta_client_capabilities(raw_.get())); }
    std::string login(const std::string &user, const std::string &pass) {
        return unwrap(varta_client_login(raw_.get(), user.c_str(), pass.c_str()));
    }
    void logout() { unwrap(varta_client_logout(raw_.get())); }

    std::string query(
        const std::string &statement,
        const std::string &params_json = "{}",
        const std::string &language = "vartaql"
    ) {
        return unwrap(varta_client_query(raw_.get(), statement.c_str(), params_json.c_str(), language.c_str()));
    }

    std::unique_ptr<Transaction> begin_transaction() {
        char tid[128] = {0};
        unwrap(varta_client_begin_txn(raw_.get(), tid, sizeof(tid)));
        return std::make_unique<Transaction>(*this, std::string(tid));
    }

    std::string cdc_since(uint64_t after_seq = 0, int limit = 100) {
        return unwrap(varta_client_cdc_since(raw_.get(), after_seq, limit));
    }

    std::string list_databases() { return unwrap(varta_client_list_databases(raw_.get())); }

private:
    friend class Transaction;

    static std::string unwrap(VartaResult res) {
        std::string body = res.body_json ? std::string(res.body_json, res.body_len) : std::string();
        if (!res.ok) {
            std::string code = res.code[0] ? std::string(res.code) : "INTERNAL";
            std::string msg = res.message[0] ? std::string(res.message) : "request failed";
            std::string req_id(res.request_id);
            long status = res.http_status;
            varta_result_free(&res);
            throw Error(std::move(code), std::move(msg), std::move(req_id), status);
        }
        varta_result_free(&res);
        return body;
    }

    std::unique_ptr<VartaClient, decltype(&varta_client_free)> raw_;
};

inline Transaction::~Transaction() {
    if (!closed_) {
        VartaResult r = varta_client_rollback_txn(client_.raw_.get(), txn_id_.c_str());
        varta_result_free(&r);
        closed_ = true;
    }
}

inline std::string Transaction::query(
    const std::string &statement,
    const std::string &params_json,
    const std::string &language
) {
    return Client::unwrap(varta_client_txn_query(
        client_.raw_.get(), txn_id_.c_str(), statement.c_str(), params_json.c_str(), language.c_str()));
}

inline std::string Transaction::commit(const std::string &request_id) {
    std::string out = Client::unwrap(varta_client_commit_txn(
        client_.raw_.get(), txn_id_.c_str(), request_id.empty() ? nullptr : request_id.c_str()));
    closed_ = true;
    return out;
}

inline void Transaction::rollback() {
    if (!closed_) {
        Client::unwrap(varta_client_rollback_txn(client_.raw_.get(), txn_id_.c_str()));
        closed_ = true;
    }
}

} // namespace vartadb
