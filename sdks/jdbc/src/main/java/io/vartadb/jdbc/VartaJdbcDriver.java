package io.vartadb.jdbc;

import io.vartadb.client.QueryLanguage;
import io.vartadb.client.VartaClient;
import io.vartadb.client.VartaException;
import java.net.URI;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.Driver;
import java.sql.DriverManager;
import java.sql.DriverPropertyInfo;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.time.Duration;
import java.util.LinkedHashMap;
import java.util.Locale;
import java.util.Map;
import java.util.Properties;
import java.util.logging.Logger;

/**
 * JDBC Type-4 Driver for VartaDB (`jdbc:vartadb://host:port[/database][?params]`).
 *
 * <p>Uses TLS 1.3 HTTPS by default via {@link VartaClient}. Plaintext {@code scheme=http}
 * is rejected for non-loopback hosts.
 */
public final class VartaJdbcDriver implements Driver {
    public static final String URL_PREFIX = "jdbc:vartadb://";

    static {
        try {
            DriverManager.registerDriver(new VartaJdbcDriver());
        } catch (SQLException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    @Override
    public boolean acceptsURL(String url) {
        return url != null && url.startsWith(URL_PREFIX);
    }

    @Override
    public Connection connect(String url, Properties info) throws SQLException {
        if (!acceptsURL(url)) {
            return null;
        }
        try {
            URI uri = URI.create("http://" + url.substring(URL_PREFIX.length()));
            String host = uri.getHost();
            if (host == null || host.isBlank()) {
                throw new SQLException("Missing host in JDBC URL: " + url, "08001");
            }
            int port = uri.getPort() > 0 ? uri.getPort() : 7443;

            Map<String, String> query = parseQuery(uri.getRawQuery());
            String scheme = pick(query, info, "scheme", "https").toLowerCase(Locale.ROOT);
            if (!"https".equals(scheme) && !"http".equals(scheme)) {
                throw new SQLException("Unsupported scheme: " + scheme, "08001");
            }
            if ("http".equals(scheme) && !isLoopback(host)) {
                throw new SQLException(
                        "Plaintext http is prohibited for non-loopback host '" + host + "'", "08001");
            }

            String dbFromPath = uri.getPath();
            if (dbFromPath != null) {
                dbFromPath = dbFromPath.replaceAll("^/+", "").trim();
            }
            String database = pick(query, info, "database", dbFromPath != null ? dbFromPath : "");
            String caCert = pick(query, info, "caCert", "");
            long timeoutMs = Long.parseLong(pick(query, info, "timeoutMs", "30000"));
            String langStr = pick(query, info, "language", "sql").toLowerCase(Locale.ROOT);
            QueryLanguage defaultLang =
                    "vartaql".equals(langStr) ? QueryLanguage.VARTAQL : QueryLanguage.SQL;

            String username = pick(query, info, "user", pick(query, info, "username", ""));
            String password = pick(query, info, "password", "");

            String baseUrl = scheme + "://" + host + ":" + port;
            Path caPath = caCert.isEmpty() ? null : Path.of(caCert);
            VartaClient client = new VartaClient(baseUrl, caPath, Duration.ofMillis(timeoutMs));
            if (!database.isEmpty() && !"default".equals(database)) {
                client.setDatabase(database);
            }
            if (!username.isEmpty()) {
                client.login(username, password);
            }
            return VartaJdbcConnection.create(client, url, database.isEmpty() ? "default" : database, defaultLang);
        } catch (SQLException e) {
            throw e;
        } catch (VartaException e) {
            throw VartaJdbcSupport.toSqlException(e);
        } catch (Exception e) {
            throw new SQLException("Failed to open VartaDB JDBC connection: " + e.getMessage(), "08001", e);
        }
    }

    @Override
    public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) {
        return new DriverPropertyInfo[] {
            new DriverPropertyInfo("user", info == null ? null : info.getProperty("user")),
            new DriverPropertyInfo("password", info == null ? null : info.getProperty("password")),
            new DriverPropertyInfo("caCert", info == null ? null : info.getProperty("caCert")),
            new DriverPropertyInfo("language", info == null ? "sql" : info.getProperty("language", "sql")),
        };
    }

    @Override
    public int getMajorVersion() {
        return 0;
    }

    @Override
    public int getMinorVersion() {
        return 1;
    }

    @Override
    public boolean jdbcCompliant() {
        return false;
    }

    @Override
    public Logger getParentLogger() throws SQLFeatureNotSupportedException {
        throw new SQLFeatureNotSupportedException("java.util.logging not used");
    }

    private static Map<String, String> parseQuery(String raw) {
        Map<String, String> map = new LinkedHashMap<>();
        if (raw == null || raw.isEmpty()) {
            return map;
        }
        for (String pair : raw.split("&")) {
            int eq = pair.indexOf('=');
            if (eq > 0) {
                String k = URLDecoder.decode(pair.substring(0, eq), StandardCharsets.UTF_8);
                String v = URLDecoder.decode(pair.substring(eq + 1), StandardCharsets.UTF_8);
                map.put(k, v);
            }
        }
        return map;
    }

    private static String pick(Map<String, String> query, Properties info, String key, String fallback) {
        if (info != null) {
            String val = info.getProperty(key);
            if (val != null) {
                return val.trim();
            }
        }
        return query.getOrDefault(key, fallback).trim();
    }

    private static boolean isLoopback(String host) {
        String h = host.toLowerCase(Locale.ROOT);
        return "127.0.0.1".equals(h) || "localhost".equals(h) || "::1".equals(h);
    }
}
