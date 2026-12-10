package io.vartadb.kafka;

import io.vartadb.client.VartaClient;
import java.net.URI;
import java.nio.file.Path;
import java.time.Duration;
import java.util.Locale;

/** Configuration for VartaDB Kafka Connect CDC Source and Transactional Sink tasks. */
public record VartaKafkaConfig(
        String baseUrl,
        String database,
        String username,
        String password,
        Path caCertPath,
        String topicPrefix,
        long initialAfterSeq,
        int batchLimit,
        Duration timeout) {

    public VartaKafkaConfig {
        if (baseUrl == null || baseUrl.isBlank()) {
            throw new IllegalArgumentException("baseUrl must not be empty");
        }
        URI uri = URI.create(baseUrl.trim());
        String scheme = uri.getScheme() == null ? "" : uri.getScheme().toLowerCase(Locale.ROOT);
        String host = uri.getHost() == null ? "" : uri.getHost().toLowerCase(Locale.ROOT);
        if ("http".equals(scheme) && !"127.0.0.1".equals(host) && !"localhost".equals(host) && !"::1".equals(host)) {
            throw new IllegalArgumentException("Plaintext http prohibited for non-loopback VartaDB host: " + host);
        }
        database = (database == null || database.isBlank()) ? "default" : database.trim();
        topicPrefix = (topicPrefix == null || topicPrefix.isBlank()) ? "vartadb" : topicPrefix.trim();
        batchLimit = batchLimit <= 0 ? 500 : batchLimit;
        timeout = timeout == null ? Duration.ofSeconds(30) : timeout;
    }

    public VartaClient createAuthenticatedClient() {
        VartaClient client = new VartaClient(baseUrl, caCertPath, timeout);
        if (!"default".equals(database)) {
            client.setDatabase(database);
        }
        if (username != null && !username.isEmpty()) {
            client.login(username, password == null ? "" : password);
        }
        return client;
    }
}
