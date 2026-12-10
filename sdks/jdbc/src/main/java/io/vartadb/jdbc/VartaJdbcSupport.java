package io.vartadb.jdbc;

import io.vartadb.client.VartaException;
import java.lang.reflect.Proxy;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.util.LinkedHashMap;
import java.util.Map;

/** Shared SQL state mapping, placeholder translation (`?` -> `$1..$N`), and fail-closed JDBC proxy helper. */
final class VartaJdbcSupport {
    private VartaJdbcSupport() {}

    static SQLException toSqlException(VartaException e) {
        String sqlState = switch (e.getCode()) {
            case "UNAUTHENTICATED", "FORBIDDEN" -> "28000";
            case "INVALID_QUERY", "TYPE_ERROR", "UNKNOWN_FIELD" -> "42000";
            case "ALREADY_EXISTS", "CONFLICT" -> "23505";
            case "NOT_FOUND" -> "42S02";
            case "DEADLINE_EXCEEDED" -> "HYT00";
            case "UNSUPPORTED_FEATURE", "UNSUPPORTED_VERSION" -> "0A000";
            default -> "HY000";
        };
        return new SQLException(e.getMessage(), sqlState, e.getHttpStatus(), e);
    }

    static SQLException unsupported(String feature) {
        return new SQLFeatureNotSupportedException("Unsupported VartaDB JDBC operation: " + feature);
    }

    @SuppressWarnings("unchecked")
    static <T> T proxy(Class<T> iface, ThrowingHandler handler) {
        return (T) Proxy.newProxyInstance(
                iface.getClassLoader(),
                new Class<?>[] {iface},
                (obj, method, args) -> {
                    if ("toString".equals(method.getName()) && method.getParameterCount() == 0) {
                        return iface.getSimpleName() + "@VartaDB";
                    }
                    if ("hashCode".equals(method.getName()) && method.getParameterCount() == 0) {
                        return System.identityHashCode(obj);
                    }
                    if ("equals".equals(method.getName()) && method.getParameterCount() == 1) {
                        return obj == args[0];
                    }
                    if ("isWrapperFor".equals(method.getName()) && method.getParameterCount() == 1) {
                        return iface.isAssignableFrom((Class<?>) args[0]);
                    }
                    if ("unwrap".equals(method.getName()) && method.getParameterCount() == 1) {
                        Class<?> target = (Class<?>) args[0];
                        if (target.isAssignableFrom(obj.getClass())) {
                            return target.cast(obj);
                        }
                        throw new SQLException("Not a wrapper for " + target.getName());
                    }
                    return handler.invoke(method.getName(), args == null ? new Object[0] : args);
                });
    }

    /**
     * Replaces positional JDBC `?` placeholders (outside quotes) with `$1, $2, ...`
     * for SQL S1/S2 parameterized execution.
     */
    static String translatePositionalParams(String sql) {
        StringBuilder sb = new StringBuilder(sql.length());
        boolean inSingle = false;
        boolean inDouble = false;
        int paramIdx = 1;
        for (int i = 0; i < sql.length(); i++) {
            char c = sql.charAt(i);
            if (c == '\'' && !inDouble) {
                sb.append(c);
                if (inSingle && i + 1 < sql.length() && sql.charAt(i + 1) == '\'') {
                    sb.append(sql.charAt(++i));
                } else {
                    inSingle = !inSingle;
                }
            } else if (c == '"' && !inSingle) {
                inDouble = !inDouble;
                sb.append(c);
            } else if (c == '?' && !inSingle && !inDouble) {
                sb.append('$').append(paramIdx++);
            } else {
                sb.append(c);
            }
        }
        return sb.toString();
    }

    static Map<String, Object> bindOneBasedParams(Map<Integer, Object> indexed) {
        Map<String, Object> out = new LinkedHashMap<>();
        for (Map.Entry<Integer, Object> entry : indexed.entrySet()) {
            out.put("$" + entry.getKey(), entry.getValue());
        }
        return out;
    }

    @FunctionalInterface
    interface ThrowingHandler {
        Object invoke(String methodName, Object[] args) throws Throwable;
    }
}
