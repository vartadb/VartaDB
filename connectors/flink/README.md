# VartaDB Apache Flink Connector (`connectors/flink`)

Menyediakan **Checkpointable CDC Source** (`VartaFlinkCdcSource`) dan **Idempotent Checkpoint-Aligned Sink** (`VartaFlinkTransactionalSink`) di atas `io.vartadb:vartadb-client` (TLS 1.3 + `request_id` idempotency lookup).

## Test Lokal

```sh
javac -d /tmp/vartadb-flink-test \
  sdks/java/src/main/java/io/vartadb/client/*.java \
  connectors/flink/src/main/java/io/vartadb/flink/*.java \
  connectors/flink/src/test/java/io/vartadb/flink/*.java
java -cp /tmp/vartadb-flink-test io.vartadb.flink.VartaFlinkConnectorTest
```
