package io.vartadb.jdbc;

import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** JDBC {@link Statement} and {@link PreparedStatement} backed by {@link VartaJdbcConnection}. */
final class VartaJdbcStatement {
    private final VartaJdbcConnection conn;
    private final String preparedTemplate;
    private final Map<Integer, Object> params = new LinkedHashMap<>();
    private ResultSet currentResultSet = null;
    private int updateCount = -1;
    private boolean closed = false;

    private VartaJdbcStatement(VartaJdbcConnection conn, String preparedTemplate) {
        this.conn = conn;
        this.preparedTemplate = preparedTemplate;
    }

    static Statement create(VartaJdbcConnection conn, String preparedSql) {
        VartaJdbcStatement impl = new VartaJdbcStatement(conn, preparedSql);
        Class<? extends Statement> iface = preparedSql != null ? PreparedStatement.class : Statement.class;
        return VartaJdbcSupport.proxy(iface, (method, args) -> switch (method) {
            case "executeQuery" -> {
                String sql = preparedSql != null ? preparedSql : (String) args[0];
                yield impl.executeQuery(sql);
            }
            case "executeUpdate" -> {
                String sql = preparedSql != null ? preparedSql : (String) args[0];
                yield impl.executeUpdate(sql);
            }
            case "execute" -> {
                String sql = preparedSql != null ? preparedSql : (String) args[0];
                yield impl.execute(sql);
            }
            case "setNull" -> {
                impl.setParam((Integer) args[0], null);
                yield null;
            }
            case "setBoolean" -> {
                impl.setParam((Integer) args[0], args[1]);
                yield null;
            }
            case "setInt" -> {
                impl.setParam((Integer) args[0], ((Number) args[1]).longValue());
                yield null;
            }
            case "setLong", "setDouble", "setFloat", "setString", "setObject" -> {
                impl.setParam((Integer) args[0], args[1]);
                yield null;
            }
            case "clearParameters" -> {
                impl.params.clear();
                yield null;
            }
            case "getResultSet" -> impl.currentResultSet;
            case "getUpdateCount" -> impl.updateCount;
            case "getMoreResults" -> false;
            case "close" -> {
                impl.close();
                yield null;
            }
            case "isClosed" -> impl.closed;
            case "getWarnings" -> null;
            case "clearWarnings" -> null;
            default -> throw VartaJdbcSupport.unsupported(iface.getSimpleName() + "." + method);
        });
    }

    private void ensureOpen() throws SQLException {
        if (closed) {
            throw new SQLException("Statement is closed", "08003");
        }
    }

    private void setParam(int index, Object value) throws SQLException {
        ensureOpen();
        if (index <= 0) {
            throw new SQLException("Parameter index must be >= 1", "07009");
        }
        params.put(index, value);
    }

    @SuppressWarnings("unchecked")
    private boolean execute(String sql) throws SQLException {
        ensureOpen();
        String translated = preparedTemplate != null ? VartaJdbcSupport.translatePositionalParams(sql) : sql;
        Map<String, Object> bound =
                preparedTemplate != null ? VartaJdbcSupport.bindOneBasedParams(params) : Collections.emptyMap();
        Map<String, Object> resp = conn.executeInternal(translated, bound, null);
        String kind = String.valueOf(resp.get("kind"));
        if ("rows".equals(kind)) {
            List<Map<String, Object>> rows = (List<Map<String, Object>>) resp.getOrDefault("rows", Collections.emptyList());
            currentResultSet = VartaJdbcResultSet.create(rows);
            updateCount = -1;
            return true;
        }
        currentResultSet = null;
        if ("mutated".equals(kind)) {
            updateCount = ((Number) resp.getOrDefault("affected", 0)).intValue();
        } else {
            updateCount = 0;
        }
        return false;
    }

    private ResultSet executeQuery(String sql) throws SQLException {
        boolean isRows = execute(sql);
        if (!isRows || currentResultSet == null) {
            return VartaJdbcResultSet.create(Collections.emptyList());
        }
        return currentResultSet;
    }

    private int executeUpdate(String sql) throws SQLException {
        execute(sql);
        return Math.max(updateCount, 0);
    }

    private void close() {
        currentResultSet = null;
        params.clear();
        closed = true;
    }
}
