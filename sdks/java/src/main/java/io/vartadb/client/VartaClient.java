package io.vartadb.client;

import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.net.http.HttpTimeoutException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import java.time.Duration;
import java.util.Collection;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.TrustManagerFactory;

/**
 * TLS-1.3-first synchronous Java connector for the VartaDB {@code /v1} HTTP JSON API.
 */
public class VartaClient {
    private final String baseUrl;
    private final Duration timeout;
    private final HttpClient httpClient;
    private volatile String token;
    private volatile String database;

    public VartaClient(String baseUrl) {
        this(baseUrl, null, Duration.ofSeconds(30));
    }

    public VartaClient(String baseUrl, Path caCertPath, Duration timeout) {
        if (baseUrl == null || baseUrl.isBlank()) {
            throw new IllegalArgumentException("baseUrl must not be empty");
        }
        this.baseUrl = baseUrl.replaceAll("/+$", "");
        this.timeout = timeout == null ? Duration.ofSeconds(30) : timeout;

        try {
            SSLContext sslContext = buildSslContext(caCertPath);
            SSLParameters sslParams = new SSLParameters();
            sslParams.setProtocols(new String[] {"TLSv1.3", "TLSv1.2"});
            sslParams.setEndpointIdentificationAlgorithm("HTTPS");

            this.httpClient = HttpClient.newBuilder()
                    .connectTimeout(this.timeout)
                    .sslContext(sslContext)
                    .sslParameters(sslParams)
                    .build();
        } catch (GeneralSecurityException | IOException e) {
            throw new VartaException("STORAGE_ERROR", "failed to initialize TLS context: " + e.getMessage(), "", 0, e);
        }
    }

    private static SSLContext buildSslContext(Path caCertPath) throws GeneralSecurityException, IOException {
        TrustManagerFactory tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        if (caCertPath != null) {
            KeyStore ks = KeyStore.getInstance(KeyStore.getDefaultType());
            ks.load(null, null);
            CertificateFactory cf = CertificateFactory.getInstance("X.509");
            try (InputStream in = Files.newInputStream(caCertPath)) {
                Collection<? extends Certificate> certs = cf.generateCertificates(in);
                if (certs.isEmpty()) {
                    throw new GeneralSecurityException("no certificates found in " + caCertPath);
                }
                int idx = 0;
                for (Certificate cert : certs) {
                    ks.setCertificateEntry("varta-ca-" + idx++, cert);
                }
            }
            tmf.init(ks);
        } else {
            tmf.init((KeyStore) null);
        }
        SSLContext ctx = SSLContext.getInstance("TLSv1.3");
        ctx.init(null, tmf.getTrustManagers(), null);
        return ctx;
    }

    public void setDatabase(String database) {
        this.database = database == null ? null : database.trim();
    }

    public String getDatabase() {
        return database;
    }

    public String getToken() {
        return token;
    }

    public Map<String, Object> health() {
        return requestJson("GET", "/v1/health", null, false);
    }

    public Map<String, Object> ready() {
        return requestJson("GET", "/v1/ready", null, false);
    }

    public String metrics() {
        return requestRaw("GET", "/v1/metrics", null, false);
    }

    public Map<String, Object> capabilities() {
        return requestJson("GET", "/v1/capabilities", null, false);
    }

    public Map<String, Object> login(String username, String password) {
        Map<String, Object> body = new LinkedHashMap<>();
        body.put("username", username);
        body.put("password", password);
        Map<String, Object> resp = requestJson("POST", "/v1/auth/login", body, false);
        Object tok = resp.get("token");
        if (!(tok instanceof String tokenStr) || tokenStr.isEmpty()) {
            throw new VartaException("INTERNAL", "login response missing token");
        }
        this.token = tokenStr;
        return resp;
    }

    public void logout() {
        requestRaw("POST", "/v1/auth/logout", null, true);
        this.token = null;
    }

    public Map<String, Object> query(String statement, Map<String, Object> params, QueryLanguage language) {
        QueryLanguage lang = validateLanguage(language);
        Map<String, Object> body = new LinkedHashMap<>();
        body.put("vql", statement);
        body.put("params", params == null ? Collections.emptyMap() : params);
        body.put("language", lang.wireValue());
        return requestJson("POST", "/v1/query", body, true);
    }

    public VartaTransaction beginTransaction() {
        Map<String, Object> resp = requestJson("POST", "/v1/transactions", null, true);
        String txnId = String.valueOf(resp.get("transaction_id"));
        return new VartaTransaction(this, txnId);
    }

    public Map<String, Object> txnQuery(
            String txnId, String statement, Map<String, Object> params, QueryLanguage language) {
        QueryLanguage lang = validateLanguage(language);
        Map<String, Object> body = new LinkedHashMap<>();
        body.put("vql", statement);
        body.put("params", params == null ? Collections.emptyMap() : params);
        body.put("language", lang.wireValue());
        return requestJson("POST", "/v1/transactions/" + encodePath(txnId) + "/query", body, true);
    }

    public long commitTransaction(String txnId, String requestId) {
        Map<String, Object> body = new LinkedHashMap<>();
        if (requestId != null && !requestId.isEmpty()) {
            body.put("request_id", requestId);
        }
        Map<String, Object> resp = requestJson("POST", "/v1/transactions/" + encodePath(txnId) + "/commit", body, true);
        Number seq = (Number) resp.get("commit_seq");
        return seq.longValue();
    }

    public void rollbackTransaction(String txnId) {
        requestRaw("POST", "/v1/transactions/" + encodePath(txnId) + "/rollback", null, true);
    }

    public Long lookupRequestId(String requestId) {
        Map<String, Object> resp = requestJson("GET", "/v1/idempotency/" + encodePath(requestId), null, true);
        Object val = resp.get("commit_seq");
        return val instanceof Number n ? n.longValue() : null;
    }

    public Map<String, Object> cdcSince(long afterSeq, int limit) {
        return requestJson("GET", "/v1/cdc?after_seq=" + afterSeq + "&limit=" + limit, null, true);
    }

    @SuppressWarnings("unchecked")
    public List<Map<String, Object>> listDatabases() {
        Map<String, Object> resp = requestJson("GET", "/v1/databases", null, true);
        Object dbs = resp.get("databases");
        return dbs instanceof List<?> list ? (List<Map<String, Object>>) list : Collections.emptyList();
    }

    public Map<String, Object> createDatabase(String name) {
        Map<String, Object> body = new LinkedHashMap<>();
        body.put("name", name);
        return requestJson("POST", "/v1/databases", body, true);
    }

    public void deleteDatabase(String name) {
        requestRaw("DELETE", "/v1/databases/" + encodePath(name), null, true);
    }

    private static QueryLanguage validateLanguage(QueryLanguage language) {
        if (language == null) {
            return QueryLanguage.VARTAQL;
        }
        return language;
    }

    private static String encodePath(String segment) {
        return URLEncoder.encode(segment, StandardCharsets.UTF_8).replace("+", "%20");
    }

    private Map<String, Object> requestJson(String method, String path, Object body, boolean auth) {
        String raw = requestRaw(method, path, body, auth);
        if (raw == null || raw.isBlank()) {
            return Collections.emptyMap();
        }
        return SimpleJson.parseObject(raw);
    }

    private String requestRaw(String method, String path, Object body, boolean auth) {
        HttpRequest.Builder builder = HttpRequest.newBuilder()
                .uri(URI.create(baseUrl + path))
                .timeout(timeout)
                .header("Accept", "application/json");

        if (auth) {
            String tok = this.token;
            if (tok == null || tok.isEmpty()) {
                throw new VartaException("UNAUTHENTICATED", "client is not logged in");
            }
            builder.header("Authorization", "Bearer " + tok);
        }
        String db = this.database;
        if (db != null && !db.isEmpty() && !"default".equals(db)) {
            builder.header("X-Varta-Database", db);
        }

        if (body != null) {
            builder.header("Content-Type", "application/json");
            builder.method(method, HttpRequest.BodyPublishers.ofString(SimpleJson.stringify(body), StandardCharsets.UTF_8));
        } else if ("POST".equals(method) || "PUT".equals(method)) {
            builder.method(method, HttpRequest.BodyPublishers.noBody());
        } else {
            builder.method(method, HttpRequest.BodyPublishers.noBody());
        }

        HttpResponse<String> resp;
        try {
            resp = httpClient.send(builder.build(), HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
        } catch (HttpTimeoutException e) {
            throw new VartaException("DEADLINE_EXCEEDED", "request timed out: " + e.getMessage(), "", 0, e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new VartaException("DEADLINE_EXCEEDED", "request interrupted", "", 0, e);
        } catch (IOException e) {
            throw new VartaException("STORAGE_ERROR", "transport error: " + e.getMessage(), "", 0, e);
        }

        int status = resp.statusCode();
        String respBody = resp.body();
        if (status < 200 || status >= 300) {
            try {
                Map<String, Object> errMap = SimpleJson.parseObject(respBody);
                String code = String.valueOf(errMap.getOrDefault("code", "INTERNAL"));
                String msg = String.valueOf(errMap.getOrDefault("message", respBody));
                String reqId = String.valueOf(errMap.getOrDefault("request_id", ""));
                throw new VartaException(code, msg, reqId, status);
            } catch (VartaException ve) {
                throw ve;
            } catch (RuntimeException ignored) {
                throw new VartaException("INTERNAL", respBody, "", status);
            }
        }
        return respBody;
    }

    /** AutoCloseable server transaction wrapper that rolls back if closed before commit. */
    public static final class VartaTransaction implements AutoCloseable {
        private final VartaClient client;
        private final String transactionId;
        private boolean closed = false;

        VartaTransaction(VartaClient client, String transactionId) {
            this.client = client;
            this.transactionId = transactionId;
        }

        public String id() {
            return transactionId;
        }

        public Map<String, Object> query(String statement, Map<String, Object> params, QueryLanguage language) {
            return client.txnQuery(transactionId, statement, params, language);
        }

        public long commit(String requestId) {
            long seq = client.commitTransaction(transactionId, requestId);
            closed = true;
            return seq;
        }

        public void rollback() {
            if (!closed) {
                client.rollbackTransaction(transactionId);
                closed = true;
            }
        }

        @Override
        public void close() {
            if (!closed) {
                rollback();
            }
        }
    }
}
