package io.vartadb.kafka;

import io.vartadb.client.VartaClient;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Resumable Kafka Connect CDC Source engine polling VartaDB {@code /v1/cdc}
 * over authenticated TLS 1.3 and emitting ordered committed change records.
 */
public final class VartaCdcSourceEngine implements AutoCloseable {
    public record CdcRecord(String topic, String key, long offsetSeq, Map<String, Object> envelope) {}

    private final VartaKafkaConfig config;
    private final VartaClient client;
    private long nextAfterSeq;

    public VartaCdcSourceEngine(VartaKafkaConfig config) {
        this.config = config;
        this.client = config.createAuthenticatedClient();
        this.nextAfterSeq = config.initialAfterSeq();
    }

    public long currentOffsetSeq() {
        return nextAfterSeq;
    }

    public void seekOffset(long afterSeq) {
        this.nextAfterSeq = Math.max(0L, afterSeq);
    }

    @SuppressWarnings("unchecked")
    public List<CdcRecord> poll() {
        Map<String, Object> resp = client.cdcSince(nextAfterSeq, config.batchLimit());
        Object rawEvents = resp.get("events");
        if (!(rawEvents instanceof List<?> events) || events.isEmpty()) {
            return Collections.emptyList();
        }
        List<CdcRecord> out = new ArrayList<>(events.size());
        for (Object item : events) {
            if (!(item instanceof Map<?, ?> rawMap)) {
                continue;
            }
            Map<String, Object> ev = (Map<String, Object>) rawMap;
            long seq = ((Number) ev.get("seq")).longValue();
            String collection = String.valueOf(ev.get("collection"));
            String id = String.valueOf(ev.get("id"));
            String op = String.valueOf(ev.get("op"));
            String topic = config.topicPrefix() + "." + collection;

            Map<String, Object> envelope = new LinkedHashMap<>();
            envelope.put("seq", seq);
            envelope.put("database", config.database());
            envelope.put("collection", collection);
            envelope.put("id", id);
            envelope.put("op", op);
            envelope.put("doc", ev.get("doc"));
            out.add(new CdcRecord(topic, collection + ":" + id, seq, envelope));
            if (seq > nextAfterSeq) {
                nextAfterSeq = seq;
            }
        }
        return out;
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
