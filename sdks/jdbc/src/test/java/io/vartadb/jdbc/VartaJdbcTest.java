package io.vartadb.jdbc;

import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Properties;
import java.util.concurrent.atomic.AtomicReference;

/** Standalone test suite for {@link VartaJdbcDriver} via {@link DriverManager}. */
public final class VartaJdbcTest {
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
        AtomicReference<String> lastQueryPayload = new AtomicReference<>("");
        AtomicReference<String> lastDbHeader = new AtomicReference<>("");
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/", ex -> {
            String path = ex.getRequestURI().getPath();
            String method = ex.getRequestMethod();
            String dbHdr = ex.getRequestHeaders().getFirst("X-Varta-Database");
            if (dbHdr != null) {
                lastDbHeader.set(dbHdr);
            }
            if ("GET".equals(method) && "/v1/health".equals(path)) {
                writeJson(ex, 200, "{\"status\":\"ok\",\"version\":\"0.1.0\"}");
            } else if ("GET".equals(method) && "/v1/capabilities".equals(path)) {
                writeJson(ex, 200, "{\"api_version\":\"/v1\",\"engine_version\":\"0.1.0-alpha\"}");
            } else if ("GET".equals(method) && "/v1/databases".equals(path)) {
                writeJson(ex, 200, "{\"databases\":[{\"name\":\"default\",\"is_default\":true,\"ready\":true}]}");
            } else if ("POST".equals(method) && "/v1/auth/login".equals(path)) {
                writeJson(ex, 200, "{\"token\":\"jdbc-tok\",\"username\":\"admin\"}");
            } else if ("POST".equals(method) && ("/v1/query".equals(path) || "/v1/transactions/tx-jdbc-1/query".equals(path))) {
                String body = new String(ex.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
                lastQueryPayload.set(body);
                if (body.contains("INSERT")) {
                    writeJson(ex, 200, "{\"kind\":\"mutated\",\"affected\":2}");
                } else {
                    writeJson(ex, 200, "{\"kind\":\"rows\",\"rows\":[{\"_id\":\"u1\",\"age\":28},{\"_id\":\"u2\",\"age\":null}],\"total_rows\":2}");
                }
            } else if ("POST".equals(method) && "/v1/transactions".equals(path)) {
                writeJson(ex, 200, "{\"transaction_id\":\"tx-jdbc-1\"}");
            } else if ("POST".equals(method) && "/v1/transactions/tx-jdbc-1/commit".equals(path)) {
                writeJson(ex, 200, "{\"commit_seq\":55}");
            } else if ("POST".equals(method) && "/v1/auth/logout".equals(path)) {
                ex.sendResponseHeaders(204, -1);
                ex.close();
            } else {
                writeJson(ex, 404, "{\"code\":\"NOT_FOUND\",\"message\":\"not found\"}");
            }
        });
        server.start();

        try {
            // Negative: plaintext non-loopback rejected by DriverManager.
            boolean caughtPlaintext = false;
            try {
                DriverManager.getConnection("jdbc:vartadb://db.example.com:7443/prod?scheme=http&user=admin&password=pw");
            } catch (SQLException e) {
                caughtPlaintext = "08001".equals(e.getSQLState());
            }
            assertTrue(caughtPlaintext, "non-loopback plaintext http must be rejected");

            // Check SQL placeholder translation preserves literal '?' inside quotes.
            String translated = VartaJdbcSupport.translatePositionalParams(
                    "SELECT * FROM users WHERE note = 'why?' AND age >= ? AND active = ?");
            assertTrue(
                    "SELECT * FROM users WHERE note = 'why?' AND age >= $1 AND active = $2".equals(translated),
                    "placeholder translation mismatch: " + translated);

            String jdbcUrl = "jdbc:vartadb://127.0.0.1:" + server.getAddress().getPort() + "/sales?scheme=http";
            Properties props = new Properties();
            props.setProperty("user", "admin");
            props.setProperty("password", "secret");

            try (Connection conn = DriverManager.getConnection(jdbcUrl, props)) {
                assertTrue(conn.isValid(2), "connection isValid");
                assertTrue("VartaDB".equals(conn.getMetaData().getDatabaseProductName()), "product name");
                assertTrue("sales".equals(conn.getCatalog()), "catalog initialized from URL");

                try (PreparedStatement ps = conn.prepareStatement("SELECT _id, age FROM users WHERE age >= ?")) {
                    ps.setInt(1, 18);
                    try (ResultSet rs = ps.executeQuery()) {
                        ResultSetMetaData meta = rs.getMetaData();
                        assertTrue(meta.getColumnCount() == 2, "2 columns");
                        assertTrue(rs.next(), "row 1 present");
                        assertTrue("u1".equals(rs.getString("_id")), "row 1 _id");
                        assertTrue(rs.getInt("age") == 28 && !rs.wasNull(), "row 1 age");
                        assertTrue(rs.next(), "row 2 present");
                        assertTrue(rs.getInt("age") == 0 && rs.wasNull(), "row 2 null age");
                        assertTrue(!rs.next(), "no row 3");
                    }
                }
                assertTrue(lastQueryPayload.get().contains("$1"), "prepared parameter $1 sent");
                assertTrue("sales".equals(lastDbHeader.get()), "X-Varta-Database header");

                conn.setAutoCommit(false);
                conn.setCatalog("ledger");
                try (Statement st = conn.createStatement()) {
                    int affected = st.executeUpdate("INSERT INTO ledger (_id) VALUES ('l1')");
                    assertTrue(affected == 2, "executeUpdate affected");
                }
                conn.commit();
                assertTrue("ledger".equals(lastDbHeader.get()), "catalog switched");
            }
            System.out.println("VartaJdbcTest: ALL PASS");
        } finally {
            server.stop(0);
        }
    }
}
