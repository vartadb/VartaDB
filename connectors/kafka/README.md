# VartaDB Apache Kafka Connect Source & Sink (`connectors/kafka`)

Menyediakan **CDC Source** (`VartaCdcSourceEngine` via `/v1/cdc` dengan tracking `after_seq`) dan **Idempotent Sink Writer** (`VartaSinkWriter` via `/v1/transactions` + `request_id` idempotency) di atas `io.vartadb:vartadb-client` (TLS 1.3).

## Test Lokal

```sh
javac -d /tmp/vartadb-kafka-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  connectors/kafka/src/main/java/io/vartadb/kafka/*.java \
  connectors/kafka/src/test/java/io/vartadb/kafka/*.java
java -cp /tmp/vartadb-kafka-test io.vartadb.kafka.VartaKafkaConnectorTest
```
