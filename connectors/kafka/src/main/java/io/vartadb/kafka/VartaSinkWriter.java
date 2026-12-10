package io.vartadb.kafka;

import io.vartadb.client.QueryLanguage;
import io.vartadb.client.VartaClient;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Parameterized VartaDB Sink writer supporting idempotent batch commits via {@code /v1/transactions}.
 */
public final class VartaSinkWriter implements AutoCloseable {
    private final VartaClient client;

    public VartaSinkWriter(VartaKafkaConfig config) {
        this.client = config.createAuthenticatedClient();
    }

    /**
     * Atomically writes a batch of documents into {@code targetCollection} using VartaQL
     * with durable idempotency {@code requestId} (replaying safely on at-least-once retries).
     */
    public long upsertBatch(String targetCollection, List<Map<String, Object>> docs, String requestId) {
        if (targetCollection == null || targetCollection.isBlank()) {
            throw new IllegalArgumentException("targetCollection must not be empty");
        }
        if (docs == null || docs.isEmpty()) {
            return 0L;
        }
        if (requestId != null && !requestId.isBlank()) {
            Long existing = client.lookupRequestId(requestId);
            if (existing != null) {
                return existing;
            }
        }
        try (VartaClient.VartaTransaction tx = client.beginTransaction()) {
            for (Map<String, Object> doc : docs) {
                Map<String, Object> params = new LinkedHashMap<>();
                params.put("doc", doc);
                tx.query(targetCollection + ".insert($doc)", params, QueryLanguage.VARTAQL);
            }
            return tx.commit(requestId);
        }
    }

    @Override
    public void close() {
        if (client.getToken() != null) {
            try {
                client.logout();
            } catch (RuntimeException ignored) {
            }
        }
    }
}
