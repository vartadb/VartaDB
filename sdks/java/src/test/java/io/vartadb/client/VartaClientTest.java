package io.vartadb.client;

import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicReference;

/** Standalone JDK 17+ test suite for {@link VartaClient} and {@link SimpleJson}. */
public final class VartaClientTest {
    private static void assertTrue(boolean cond, String msg) {
        if (!cond) {
            throw new AssertionError(msg);
        }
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
        AtomicReference<String> seenDbHeader = new AtomicReference<>("");
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/", ex -> {
            String path = ex.getRequestURI().getPath();
            String method = ex.getRequestMethod();
            String dbHdr = ex.getRequestHeaders().getFirst("X-Varta-Database");
            if (dbHdr != null) {
                seenDbHeader.set(dbHdr);
            }
            if ("GET".equals(method) && "/v1/health".equals(path)) {
                writeJson(ex, 200, "{\"status\":\"ok\",\"version\":\"0.1.0\"}");
            } else if ("POST".equals(method) && "/v1/auth/login".equals(path)) {
                writeJson(ex, 200, "{\"token\":\"java-tok\",\"username\":\"admin\"}");
            } else if ("POST".equals(method) && "/v1/query".equals(path)) {
                String auth = ex.getRequestHeaders().getFirst("Authorization");
                if (!"Bearer java-tok".equals(auth)) {
                    writeJson(ex, 401, "{\"code\":\"UNAUTHENTICATED\",\"message\":\"denied\",\"request_id\":\"r-1\"}");
                    return;
                }
                String req = new String(ex.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
                Map<String, Object> parsed = SimpleJson.parseObject(req);
                writeJson(ex, 200, "{\"kind\":\"rows\",\"rows\":[{\"lang\":\"" + parsed.get("language") + "\"}],\"total_rows\":1}");
            } else if ("POST".equals(method) && "/v1/transactions".equals(path)) {
                writeJson(ex, 200, "{\"transaction_id\":\"tx-java-1\"}");
            } else if ("POST".equals(method) && "/v1/transactions/tx-java-1/commit".equals(path)) {
                writeJson(ex, 200, "{\"commit_seq\":99}");
            } else if ("GET".equals(method) && "/v1/idempotency/req-1".equals(path)) {
                writeJson(ex, 200, "{\"request_id\":\"req-1\",\"commit_seq\":99}");
            } else if ("GET".equals(method) && "/v1/databases".equals(path)) {
                writeJson(ex, 200, "{\"databases\":[{\"name\":\"default\",\"is_default\":true,\"collection_count\":2,\"commit_seq\":99,\"ready\":true}]}");
            } else if ("GET".equals(method) && "/v1/cdc".equals(path)) {
                writeJson(ex, 200, "{\"events\":[],\"latest_seq\":99}");
            } else if ("GET".equals(method) && "/v1/slow".equals(path)) {
                try {
                    Thread.sleep(250);
                } catch (InterruptedException ignored) {
                }
                writeJson(ex, 200, "{\"status\":\"late\"}");
            } else if ("POST".equals(method) && "/v1/auth/logout".equals(path)) {
                ex.sendResponseHeaders(204, -1);
                ex.close();
            } else {
                writeJson(ex, 403, "{\"code\":\"FORBIDDEN\",\"message\":\"forbidden\",\"request_id\":\"r-err\"}");
            }
        });
        server.start();

        try {
            String baseUrl = "http://127.0.0.1:" + server.getAddress().getPort();
            VartaClient client = new VartaClient(baseUrl, null, Duration.ofSeconds(5));
            client.setDatabase("billing");

            // Negative: query without login must fail closed locally.
            boolean caughtUnauth = false;
            try {
                client.query("users.take(1)", null, QueryLanguage.VARTAQL);
            } catch (VartaException e) {
                caughtUnauth = "UNAUTHENTICATED".equals(e.getCode());
            }
            assertTrue(caughtUnauth, "expected UNAUTHENTICATED before login");

            Map<String, Object> health = client.health();
            assertTrue("ok".equals(health.get("status")), "health status ok");

            client.login("admin", "secret");
            Map<String, Object> qres = client.query("SELECT * FROM users WHERE age >= $1", Map.of("$1", 21), QueryLanguage.SQL);
            assertTrue("rows".equals(qres.get("kind")), "query kind rows");
            assertTrue("billing".equals(seenDbHeader.get()), "X-Varta-Database propagated");

            try (VartaClient.VartaTransaction tx = client.beginTransaction()) {
                assertTrue("tx-java-1".equals(tx.id()), "transaction id");
                long seq = tx.commit("req-1");
                assertTrue(seq == 99L, "commit seq 99");
            }

            assertTrue(Long.valueOf(99L).equals(client.lookupRequestId("req-1")), "idempotency seq");
            List<Map<String, Object>> dbs = client.listDatabases();
            assertTrue(dbs.size() == 1 && "default".equals(dbs.get(0).get("name")), "listDatabases");
            assertTrue(Long.valueOf(99L).equals(client.cdcSince(0, 50).get("latest_seq")), "cdcSince");

            // Negative: server error envelope decoded into VartaException.
            boolean caughtForbidden = false;
            try {
                client.createDatabase("bad_route");
            } catch (VartaException e) {
                caughtForbidden = "FORBIDDEN".equals(e.getCode()) && "r-err".equals(e.getRequestId());
            }
            assertTrue(caughtForbidden, "expected FORBIDDEN error mapping");

            client.logout();
            assertTrue(client.getToken() == null, "token cleared on logout");

            // Negative: nested JSON depth guard.
            String deepJson = "[".repeat(70) + "1" + "]".repeat(70);
            boolean caughtDepth = false;
            try {
                SimpleJson.parse(deepJson);
            } catch (VartaException e) {
                caughtDepth = "INVALID_QUERY".equals(e.getCode());
            }
            assertTrue(caughtDepth, "expected JSON depth limit rejection");

            // Negative: timeout mapped to DEADLINE_EXCEEDED via /v1/slow.
            VartaClient shortClient = new VartaClient(baseUrl, null, Duration.ofMillis(40));
            shortClient.login("admin", "secret");
            // Directly point shortClient to slow handler through /v1/metrics -> delay or simulate via custom slow context:
            HttpServer slowServer = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
            slowServer.createContext("/v1/health", ex -> {
                try {
                    Thread.sleep(250);
                } catch (InterruptedException ignored) {
                }
                writeJson(ex, 200, "{\"status\":\"late\"}");
            });
            slowServer.start();
            try {
                VartaClient timedOutClient = new VartaClient("http://127.0.0.1:" + slowServer.getAddress().getPort(), null, Duration.ofMillis(40));
                boolean caughtTimeout = false;
                try {
                    timedOutClient.health();
                } catch (VartaException e) {
                    caughtTimeout = "DEADLINE_EXCEEDED".equals(e.getCode());
                }
                assertTrue(caughtTimeout, "expected DEADLINE_EXCEEDED on timeout");
            } finally {
                slowServer.stop(0);
            }

            System.out.println("VartaClientTest: ALL PASS");
        } finally {
            server.stop(0);
        }
    }
}
