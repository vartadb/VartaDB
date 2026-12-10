#include "vartadb.hpp"

#include <cassert>
#include <iostream>
#include <string>

int main(int argc, char **argv) {
    if (argc < 2) {
        std::cerr << "Usage: " << argv[0] << " <port>\n";
        return 2;
    }
    const std::string base_url = std::string("http://127.0.0.1:") + argv[1];

    // Negative: non-loopback plaintext rejected
    bool rejected_plain = false;
    try {
        vartadb::Client bad("http://db.example.com:7443");
    } catch (const vartadb::Error &e) {
        rejected_plain = (e.code() == "08001");
    }
    assert(rejected_plain);

    vartadb::Client client(base_url, "", 5000);
    client.set_database("orders");

    // Negative: unauthenticated query fails locally
    bool caught_unauth = false;
    try {
        client.query("users.take(1)");
    } catch (const vartadb::Error &e) {
        caught_unauth = (e.code() == "UNAUTHENTICATED");
    }
    assert(caught_unauth);

    assert(client.health().find("\"ok\"") != std::string::npos);
    client.login("admin", "secret");
    assert(!client.token().empty());

    std::string res = client.query("SELECT _id FROM users WHERE age >= $1", "{\"$1\":21}", "sql");
    assert(res.find("\"u1\"") != std::string::npos);

    // Negative: invalid language
    bool caught_lang = false;
    try {
        client.query("x", "{}", "cypher");
    } catch (const vartadb::Error &e) {
        caught_lang = (e.code() == "INVALID_QUERY");
    }
    assert(caught_lang);

    auto tx = client.begin_transaction();
    assert(tx->id() == "tx-cpp-1");
    std::string cres = tx->commit("req-cpp-1");
    assert(cres.find("44") != std::string::npos);

    assert(client.list_databases().find("\"default\"") != std::string::npos);
    assert(client.cdc_since(0, 10).find("44") != std::string::npos);

    client.logout();
    assert(client.token().empty());

    std::cout << "VartaDB C11 / C++17 SDK tests: ALL PASS\n";
    return 0;
}
