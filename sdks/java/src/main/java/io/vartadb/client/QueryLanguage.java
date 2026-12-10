package io.vartadb.client;

/** Supported VartaDB query languages for /v1/query and transaction queries. */
public enum QueryLanguage {
    VARTAQL("vartaql"),
    SQL("sql");

    private final String wireValue;

    QueryLanguage(String wireValue) {
        this.wireValue = wireValue;
    }

    public String wireValue() {
        return wireValue;
    }
}
