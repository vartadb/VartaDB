package io.vartadb.flink;

import io.vartadb.client.VartaClient;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;

/**
 * Checkpoint-capable VartaDB CDC Source adapter for Apache Flink streaming pipelines.
 * Tracks committed {@code afterSeq} state for deterministic snapshot/restore.
 */
public final class VartaFlinkCdcSource implements AutoCloseable {
    private final VartaClient client;
    private final int batchLimit;
    private long checkpointSeq;

    public VartaFlinkCdcSource(
            String baseUrl,
            String database,
            String username,
            String password,
            Path caCertPath,
            long initialAfterSeq,
            int batchLimit,
            Duration timeout) {
        this.client = new VartaClient(baseUrl, caCertPath, timeout);
        if (database != null && !database.isBlank() && !"default".equals(database)) {
            this.client.setDatabase(database);
        }
        if (username != null && !username.isEmpty()) {
            this.client.login(username, password == null ? "" : password);
        }
        this.checkpointSeq = Math.max(0L, initialAfterSeq);
        this.batchLimit = batchLimit <= 0 ? 500 : batchLimit;
    }

    public long snapshotState() {
        return checkpointSeq;
    }

    public void restoreState(long restoredAfterSeq) {
        this.checkpointSeq = Math.max(0L, restoredAfterSeq);
    }

    @SuppressWarnings("unchecked")
    public List<Map<String, Object>> pollNextBatch() {
        Map<String, Object> resp = client.cdcSince(checkpointSeq, batchLimit);
        Object rawEvents = resp.get("events");
        if (!(rawEvents instanceof List<?> events) || events.isEmpty()) {
            return Collections.emptyList();
        }
        List<Map<String, Object>> batch = new ArrayList<>(events.size());
        for (Object item : events) {
            if (item instanceof Map<?, ?> m) {
                Map<String, Object> ev = (Map<String, Object>) m;
                long seq = ((Number) ev.get("seq")).longValue();
                batch.add(ev);
                if (seq > checkpointSeq) {
                    checkpointSeq = seq;
                }
            }
        }
        return batch;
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
