package io.vartadb.flink;

import io.vartadb.client.QueryLanguage;
import io.vartadb.client.VartaClient;
import java.nio.file.Path;
import java.time.Duration;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Idempotent checkpoint-aligned sink for Apache Flink writing to VartaDB
 * using deterministic {@code request_id} per {@code (jobTaskId, checkpointId)}.
 */
public final class VartaFlinkTransactionalSink implements AutoCloseable {
    private final VartaClient client;
    private final String jobTaskId;

    public VartaFlinkTransactionalSink(
            String baseUrl,
            String database,
            String username,
            String password,
            Path caCertPath,
            String jobTaskId,
            Duration timeout) {
        this.client = new VartaClient(baseUrl, caCertPath, timeout);
        if (database != null && !database.isBlank() && !"default".equals(database)) {
            this.client.setDatabase(database);
        }
        if (username != null && !username.isEmpty()) {
            this.client.login(username, password == null ? "" : password);
        }
        this.jobTaskId = (jobTaskId == null || jobTaskId.isBlank()) ? "flink-task-0" : jobTaskId;
    }

    public long commitCheckpointBatch(long checkpointId, String collection, List<Map<String, Object>> docs) {
        if (docs == null || docs.isEmpty()) {
            return 0L;
        }
        String reqId = "flink-" + jobTaskId + "-ckpt-" + checkpointId;
        Long alreadyCommitted = client.lookupRequestId(reqId);
        if (alreadyCommitted != null) {
            return alreadyCommitted;
        }
        try (VartaClient.VartaTransaction tx = client.beginTransaction()) {
            for (Map<String, Object> doc : docs) {
                Map<String, Object> params = new LinkedHashMap<>();
                params.put("doc", doc);
                tx.query(collection + ".insert($doc)", params, QueryLanguage.VARTAQL);
            }
            return tx.commit(reqId);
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
