package io.vartadb.kafka;

import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;

public final class VartaKafkaConnectorTest {
    private static void assertTrue(boolean cond, String msg) {
        if (!cond) throw new AssertionError(msg);
    }

    private static void writeJson(com.sun.net.httpserver.HttpExchange ex, int status, String body) throws IOException {
        byte[] bytes = body.getBytes(StandardCharsets.UTF_8);
        ex.getResponseHeaders().set("Content-Type", "application/json");
        ex.sendResponseHeaders(status, bytes.length);
        try (OutputStream out = ex.getResponseBody()) {
            out.write(bytes);
        }
    }

    public static void main(String[] args) throws Exception {
        AtomicInteger commitCalls = new AtomicInteger(0);
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/", ex -> {
            String path = ex.getRequestURI().getPath();
            String method = ex.getRequestMethod();
            if ("POST".equals(method) && "/v1/auth/login".equals(path)) {
                writeJson(ex, 200, "{\"token\":\"kafka-tok\",\"username\":\"svc_kafka\"}");
            } else if ("GET".equals(method) && "/v1/cdc".equals(path)) {
                String q = ex.getRequestURI().getQuery();
                if (q != null && q.contains("after_seq=0")) {
                    writeJson(ex, 200, "{\"events\":[{\"seq\":1,\"collection\":\"orders\",\"id\":\"o1\",\"op\":\"put\",\"doc\":{\"_id\":\"o1\"}}],\"latest_seq\":1}");
                } else {
                    writeJson(ex, 200, "{\"events\":[],\"latest_seq\":1}");
                }
            } else if ("GET".equals(method) && "/v1/idempotency/kafka-batch-1".equals(path)) {
                if (commitCalls.get() > 0) {
                    writeJson(ex, 200, "{\"request_id\":\"kafka-batch-1\",\"commit_seq\":12}");
                } else {
                    writeJson(ex, 200, "{\"request_id\":\"kafka-batch-1\",\"commit_seq\":null}");
                }
            } else if ("POST".equals(method) && "/v1/transactions".equals(path)) {
                writeJson(ex, 200, "{\"transaction_id\":\"tx-k-1\"}");
            } else if ("POST".equals(method) && "/v1/transactions/tx-k-1/query".equals(path)) {
                writeJson(ex, 200, "{\"kind\":\"mutated\",\"affected\":1}");
            } else if ("POST".equals(method) && "/v1/transactions/tx-k-1/commit".equals(path)) {
                commitCalls.incrementAndGet();
                writeJson(ex, 200, "{\"commit_seq\":12}");
            } else if ("POST".equals(method) && "/v1/auth/logout".equals(path)) {
                ex.sendResponseHeaders(204, -1);
                ex.close();
            } else {
                writeJson(ex, 404, "{\"code\":\"NOT_FOUND\",\"message\":\"not found\"}");
            }
        });
        server.start();

        try {
            // Negative: non-loopback plaintext rejected
            boolean caughtPlain = false;
            try {
                new VartaKafkaConfig("http://kafka-broker.internal:7443", "default", "u", "p", null, "v", 0, 100, Duration.ofSeconds(5));
            } catch (IllegalArgumentException e) {
                caughtPlain = true;
            }
            assertTrue(caughtPlain, "non-loopback plaintext rejected");

            String url = "http://127.0.0.1:" + server.getAddress().getPort();
            VartaKafkaConfig cfg = new VartaKafkaConfig(url, "prod", "svc_kafka", "pw", null, "varta", 0, 100, Duration.ofSeconds(5));

            try (VartaCdcSourceEngine src = new VartaCdcSourceEngine(cfg)) {
                var batch1 = src.poll();
                assertTrue(batch1.size() == 1 && "varta.orders".equals(batch1.get(0).topic()) && src.currentOffsetSeq() == 1, "poll batch 1");
                assertTrue(src.poll().isEmpty(), "poll batch 2 empty");
            }

            try (VartaSinkWriter sink = new VartaSinkWriter(cfg)) {
                long seq1 = sink.upsertBatch("orders", List.of(Map.of("_id", "o2", "total", 50)), "kafka-batch-1");
                long seq2 = sink.upsertBatch("orders", List.of(Map.of("_id", "o2", "total", 50)), "kafka-batch-1");
                assertTrue(seq1 == 12L && seq2 == 12L && commitCalls.get() == 1, "idempotent sink replay skipped duplicate commit");
            }
            System.out.println("VartaKafkaConnectorTest: ALL PASS");
        } finally {
            server.stop(0);
        }
    }
}
