package io.vartadb.flink;

import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;

public final class VartaFlinkConnectorTest {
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
        AtomicInteger commits = new AtomicInteger(0);
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/", ex -> {
            String path = ex.getRequestURI().getPath();
            String method = ex.getRequestMethod();
            if ("POST".equals(method) && "/v1/auth/login".equals(path)) {
                writeJson(ex, 200, "{\"token\":\"flink-tok\",\"username\":\"svc_flink\"}");
            } else if ("GET".equals(method) && "/v1/cdc".equals(path)) {
                String q = ex.getRequestURI().getQuery();
                if (q != null && q.contains("after_seq=5")) {
                    writeJson(ex, 200, "{\"events\":[{\"seq\":6,\"collection\":\"txns\",\"id\":\"t6\",\"op\":\"put\",\"doc\":{\"_id\":\"t6\"}}],\"latest_seq\":6}");
                } else {
                    writeJson(ex, 200, "{\"events\":[],\"latest_seq\":6}");
                }
            } else if ("GET".equals(method) && "/v1/idempotency/flink-subtask0-ckpt-10".equals(path)) {
                if (commits.get() > 0) {
                    writeJson(ex, 200, "{\"request_id\":\"flink-subtask0-ckpt-10\",\"commit_seq\":31}");
                } else {
                    writeJson(ex, 200, "{\"request_id\":\"flink-subtask0-ckpt-10\",\"commit_seq\":null}");
                }
            } else if ("POST".equals(method) && "/v1/transactions".equals(path)) {
                writeJson(ex, 200, "{\"transaction_id\":\"tx-fl-1\"}");
            } else if ("POST".equals(method) && "/v1/transactions/tx-fl-1/query".equals(path)) {
                writeJson(ex, 200, "{\"kind\":\"mutated\",\"affected\":1}");
            } else if ("POST".equals(method) && "/v1/transactions/tx-fl-1/commit".equals(path)) {
                commits.incrementAndGet();
                writeJson(ex, 200, "{\"commit_seq\":31}");
            } else if ("POST".equals(method) && "/v1/auth/logout".equals(path)) {
                ex.sendResponseHeaders(204, -1);
                ex.close();
            } else {
                writeJson(ex, 404, "{\"code\":\"NOT_FOUND\",\"message\":\"not found\"}");
            }
        });
        server.start();

        try {
            String url = "http://127.0.0.1:" + server.getAddress().getPort();
            try (VartaFlinkCdcSource src = new VartaFlinkCdcSource(url, "analytics", "svc_flink", "pw", null, 0, 100, Duration.ofSeconds(5))) {
                src.restoreState(5);
                var batch = src.pollNextBatch();
                assertTrue(batch.size() == 1 && src.snapshotState() == 6L, "flink checkpoint seq updated");
            }

            try (VartaFlinkTransactionalSink sink = new VartaFlinkTransactionalSink(url, "analytics", "svc_flink", "pw", null, "subtask0", Duration.ofSeconds(5))) {
                long seq1 = sink.commitCheckpointBatch(10L, "txns", List.of(Map.of("_id", "t7", "amt", 100)));
                long seq2 = sink.commitCheckpointBatch(10L, "txns", List.of(Map.of("_id", "t7", "amt", 100)));
                assertTrue(seq1 == 31L && seq2 == 31L && commits.get() == 1, "flink checkpoint replay idempotent");
            }
            System.out.println("VartaFlinkConnectorTest: ALL PASS");
        } finally {
            server.stop(0);
        }
    }
}
