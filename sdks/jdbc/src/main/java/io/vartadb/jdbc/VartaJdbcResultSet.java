package io.vartadb.jdbc;

import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;

/** JDBC forward-only {@link ResultSet} & {@link ResultSetMetaData}. */
final class VartaJdbcResultSet {
    private final List<Map<String, Object>> rows;
    private final List<String> columns;
    private int cursor = -1;
    private boolean lastWasNull = false;
    private boolean closed = false;

    private VartaJdbcResultSet(List<Map<String, Object>> rows) {
        this.rows = rows;
        Set<String> cols = new LinkedHashSet<>();
        for (Map<String, Object> row : rows) {
            cols.addAll(row.keySet());
        }
        this.columns = new ArrayList<>(cols);
    }

    static ResultSet create(List<Map<String, Object>> rows) {
        VartaJdbcResultSet impl = new VartaJdbcResultSet(rows);
        return impl.asResultSetProxy();
    }

    private ResultSet asResultSetProxy() {
        return VartaJdbcSupport.proxy(ResultSet.class, (method, args) -> switch (method) {
            case "next" -> next();
            case "close" -> {
                closed = true;
                yield null;
            }
            case "isClosed" -> closed;
            case "wasNull" -> lastWasNull;
            case "findColumn" -> findColumn((String) args[0]);
            case "getObject" -> getByArg(args[0]);
            case "getString" -> {
                Object v = getByArg(args[0]);
                yield v == null ? null : String.valueOf(v);
            }
            case "getInt" -> {
                Object v = getByArg(args[0]);
                yield v == null ? 0 : asNumber(v).intValue();
            }
            case "getLong" -> {
                Object v = getByArg(args[0]);
                yield v == null ? 0L : asNumber(v).longValue();
            }
            case "getDouble" -> {
                Object v = getByArg(args[0]);
                yield v == null ? 0.0 : asNumber(v).doubleValue();
            }
            case "getBoolean" -> {
                Object v = getByArg(args[0]);
                if (v == null) {
                    yield false;
                }
                yield v instanceof Boolean b ? b : Boolean.parseBoolean(String.valueOf(v));
            }
            case "getMetaData" -> createMetaData();
            case "getWarnings" -> null;
            case "clearWarnings" -> null;
            default -> throw VartaJdbcSupport.unsupported("ResultSet." + method);
        });
    }

    private boolean next() throws SQLException {
        if (closed) {
            throw new SQLException("ResultSet is closed", "08003");
        }
        cursor++;
        return cursor < rows.size();
    }

    private int findColumn(String label) throws SQLException {
        int idx = columns.indexOf(label);
        if (idx < 0) {
            throw new SQLException("Column not found: " + label, "42S22");
        }
        return idx + 1;
    }

    private Object getByArg(Object arg) throws SQLException {
        if (closed) {
            throw new SQLException("ResultSet is closed", "08003");
        }
        if (cursor < 0 || cursor >= rows.size()) {
            throw new SQLException("ResultSet cursor out of bounds", "24000");
        }
        Map<String, Object> row = rows.get(cursor);
        Object val;
        if (arg instanceof Integer idx) {
            if (idx < 1 || idx > columns.size()) {
                throw new SQLException("Column index out of bounds: " + idx, "07009");
            }
            val = row.get(columns.get(idx - 1));
        } else {
            val = row.get(String.valueOf(arg));
        }
        lastWasNull = (val == null);
        return val;
    }

    private static Number asNumber(Object v) throws SQLException {
        if (v instanceof Number n) {
            return n;
        }
        try {
            return Double.parseDouble(String.valueOf(v));
        } catch (NumberFormatException e) {
            throw new SQLException("Cannot convert value to number: " + v, "22003", e);
        }
    }

    private ResultSetMetaData createMetaData() {
        return VartaJdbcSupport.proxy(ResultSetMetaData.class, (method, args) -> switch (method) {
            case "getColumnCount" -> columns.size();
            case "getColumnName", "getColumnLabel" -> columns.get(((Integer) args[0]) - 1);
            case "getColumnType" -> Types.VARCHAR;
            case "getColumnTypeName" -> "ANY";
            default -> throw VartaJdbcSupport.unsupported("ResultSetMetaData." + method);
        });
    }
}
