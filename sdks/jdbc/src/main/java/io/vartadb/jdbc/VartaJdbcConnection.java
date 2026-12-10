package io.vartadb.jdbc;

import io.vartadb.client.QueryLanguage;
import io.vartadb.client.VartaClient;
import io.vartadb.client.VartaException;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * JDBC {@link Connection} backed by {@link VartaClient}.
 */
final class VartaJdbcConnection {
    private final VartaClient client;
    private final String url;
    private QueryLanguage defaultLanguage;
    private String catalog;
    private boolean autoCommit = true;
    private boolean closed = false;
    private boolean readOnly = false;
    private VartaClient.VartaTransaction activeTxn = null;

    private VartaJdbcConnection(VartaClient client, String url, String catalog, QueryLanguage defaultLanguage) {
        this.client = client;
        this.url = url;
        this.catalog = catalog;
        this.defaultLanguage = defaultLanguage;
    }

    static Connection create(VartaClient client, String url, String catalog, QueryLanguage defaultLanguage) {
        VartaJdbcConnection impl = new VartaJdbcConnection(client, url, catalog, defaultLanguage);
        return impl.asConnectionProxy();
    }

    private Connection asConnectionProxy() {
        return VartaJdbcSupport.proxy(Connection.class, (method, args) -> switch (method) {
            case "createStatement" -> createStatement();
            case "prepareStatement" -> prepareStatement((String) args[0]);
            case "setAutoCommit" -> {
                setAutoCommit((Boolean) args[0]);
                yield null;
            }
            case "getAutoCommit" -> autoCommit;
            case "commit" -> {
                commit();
                yield null;
            }
            case "rollback" -> {
                rollback();
                yield null;
            }
            case "close" -> {
                close();
                yield null;
            }
            case "isClosed" -> closed;
            case "isValid" -> isValid();
            case "setCatalog" -> {
                setCatalog((String) args[0]);
                yield null;
            }
            case "getCatalog" -> catalog;
            case "setReadOnly" -> {
                readOnly = (Boolean) args[0];
                yield null;
            }
            case "isReadOnly" -> readOnly;
            case "getTransactionIsolation" -> Connection.TRANSACTION_REPEATABLE_READ;
            case "setTransactionIsolation" -> {
                int lvl = (Integer) args[0];
                if (lvl != Connection.TRANSACTION_REPEATABLE_READ) {
                    throw VartaJdbcSupport.unsupported("isolation level " + lvl + " (VartaDB P2 supports Snapshot Isolation)");
                }
                yield null;
            }
            case "getMetaData" -> createMetaData();
            case "getWarnings" -> null;
            case "clearWarnings" -> null;
            default -> throw VartaJdbcSupport.unsupported(method);
        });
    }

    private void ensureOpen() throws SQLException {
        if (closed) {
            throw new SQLException("Connection is closed", "08003");
        }
    }

    private Statement createStatement() throws SQLException {
        ensureOpen();
        return VartaJdbcStatement.create(this, null);
    }

    private PreparedStatement prepareStatement(String sql) throws SQLException {
        ensureOpen();
        return (PreparedStatement) VartaJdbcStatement.create(this, sql);
    }

    Map<String, Object> executeInternal(String statement, Map<String, Object> params, QueryLanguage langOverride)
            throws SQLException {
        ensureOpen();
        QueryLanguage lang = langOverride != null ? langOverride : defaultLanguage;
        try {
            if (!autoCommit) {
                if (activeTxn == null) {
                    activeTxn = client.beginTransaction();
                }
                return activeTxn.query(statement, params == null ? Collections.emptyMap() : params, lang);
            }
            return client.query(statement, params == null ? Collections.emptyMap() : params, lang);
        } catch (VartaException e) {
            throw VartaJdbcSupport.toSqlException(e);
        }
    }

    private void setAutoCommit(boolean newAutoCommit) throws SQLException {
        ensureOpen();
        if (this.autoCommit == newAutoCommit) {
            return;
        }
        if (newAutoCommit && activeTxn != null) {
            commit();
        }
        this.autoCommit = newAutoCommit;
    }

    private void commit() throws SQLException {
        ensureOpen();
        if (autoCommit) {
            throw new SQLException("Cannot commit when autoCommit is true", "25000");
        }
        if (activeTxn != null) {
            try {
                activeTxn.commit(null);
            } catch (VartaException e) {
                throw VartaJdbcSupport.toSqlException(e);
            } finally {
                activeTxn = null;
            }
        }
    }

    private void rollback() throws SQLException {
        ensureOpen();
        if (autoCommit) {
            throw new SQLException("Cannot rollback when autoCommit is true", "25000");
        }
        if (activeTxn != null) {
            try {
                activeTxn.rollback();
            } catch (VartaException e) {
                throw VartaJdbcSupport.toSqlException(e);
            } finally {
                activeTxn = null;
            }
        }
    }

    private void setCatalog(String newCatalog) throws SQLException {
        ensureOpen();
        this.catalog = (newCatalog == null || newCatalog.isBlank()) ? "default" : newCatalog.trim();
        client.setDatabase(this.catalog);
    }

    private boolean isValid() {
        if (closed) {
            return false;
        }
        try {
            Map<String, Object> h = client.health();
            return "ok".equals(h.get("status"));
        } catch (RuntimeException e) {
            return false;
        }
    }

    private void close() throws SQLException {
        if (closed) {
            return;
        }
        try {
            if (activeTxn != null) {
                try {
                    activeTxn.rollback();
                } catch (RuntimeException ignored) {
                }
                activeTxn = null;
            }
            if (client.getToken() != null) {
                try {
                    client.logout();
                } catch (VartaException e) {
                    throw VartaJdbcSupport.toSqlException(e);
                }
            }
        } finally {
            closed = true;
        }
    }

    private DatabaseMetaData createMetaData() {
        return VartaJdbcSupport.proxy(DatabaseMetaData.class, (method, args) -> switch (method) {
            case "getDatabaseProductName" -> "VartaDB";
            case "getDatabaseProductVersion" -> {
                try {
                    yield String.valueOf(client.capabilities().getOrDefault("engine_version", "0.1.0-alpha"));
                } catch (RuntimeException e) {
                    yield "0.1.0-alpha";
                }
            }
            case "getDriverName" -> "VartaDB Type-4 JDBC Driver";
            case "getDriverVersion" -> "0.1.0-alpha";
            case "getDriverMajorVersion" -> 0;
            case "getDriverMinorVersion" -> 1;
            case "getURL" -> url;
            case "getCatalogs" -> buildCatalogsResultSet();
            case "supportsTransactions" -> true;
            case "supportsTransactionIsolationLevel" -> ((Integer) args[0]) == Connection.TRANSACTION_REPEATABLE_READ;
            case "getDefaultTransactionIsolation" -> Connection.TRANSACTION_REPEATABLE_READ;
            case "getConnection" -> asConnectionProxy();
            default -> throw VartaJdbcSupport.unsupported("DatabaseMetaData." + method);
        });
    }

    private ResultSet buildCatalogsResultSet() {
        List<Map<String, Object>> rows = new ArrayList<>();
        try {
            for (Map<String, Object> db : client.listDatabases()) {
                Map<String, Object> row = new LinkedHashMap<>();
                row.put("TABLE_CAT", db.get("name"));
                rows.add(row);
            }
        } catch (RuntimeException e) {
            Map<String, Object> row = new LinkedHashMap<>();
            row.put("TABLE_CAT", catalog);
            rows.add(row);
        }
        return VartaJdbcResultSet.create(rows);
    }
}
