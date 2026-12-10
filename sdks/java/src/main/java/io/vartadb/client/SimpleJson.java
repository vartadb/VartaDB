package io.vartadb.client;

import java.util.ArrayList;
import java.util.Collection;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Bounded RFC 8259 JSON parser and serializer using only JDK stdlib.
 * Rejects nesting deeper than MAX_DEPTH to prevent stack exhaustion.
 */
final class SimpleJson {
    static final int MAX_DEPTH = 64;

    private final String input;
    private int pos;

    private SimpleJson(String input) {
        this.input = input;
        this.pos = 0;
    }

    static Object parse(String json) {
        if (json == null) {
            throw new VartaException("INTERNAL", "null JSON input");
        }
        SimpleJson parser = new SimpleJson(json);
        Object val = parser.parseValue(0);
        parser.skipWhitespace();
        if (parser.pos != parser.input.length()) {
            throw new VartaException("INTERNAL", "unexpected trailing characters in JSON at index " + parser.pos);
        }
        return val;
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> parseObject(String json) {
        Object parsed = parse(json);
        if (!(parsed instanceof Map<?, ?>)) {
            throw new VartaException("INTERNAL", "expected JSON object");
        }
        return (Map<String, Object>) parsed;
    }

    static String stringify(Object value) {
        StringBuilder sb = new StringBuilder();
        writeValue(value, sb, 0);
        return sb.toString();
    }

    private static void writeValue(Object value, StringBuilder sb, int depth) {
        if (depth > MAX_DEPTH) {
            throw new VartaException("INVALID_QUERY", "JSON serialization depth exceeds limit " + MAX_DEPTH);
        }
        if (value == null) {
            sb.append("null");
        } else if (value instanceof Boolean b) {
            sb.append(b ? "true" : "false");
        } else if (value instanceof Number n) {
            if (value instanceof Double d && (!Double.isFinite(d))) {
                throw new VartaException("INVALID_QUERY", "non-finite double not allowed in JSON");
            }
            if (value instanceof Float f && (!Float.isFinite(f))) {
                throw new VartaException("INVALID_QUERY", "non-finite float not allowed in JSON");
            }
            sb.append(n);
        } else if (value instanceof String s) {
            writeString(s, sb);
        } else if (value instanceof Map<?, ?> map) {
            sb.append('{');
            boolean first = true;
            for (Map.Entry<?, ?> entry : map.entrySet()) {
                if (!first) {
                    sb.append(',');
                }
                first = false;
                writeString(String.valueOf(entry.getKey()), sb);
                sb.append(':');
                writeValue(entry.getValue(), sb, depth + 1);
            }
            sb.append('}');
        } else if (value instanceof Collection<?> col) {
            sb.append('[');
            boolean first = true;
            for (Object item : col) {
                if (!first) {
                    sb.append(',');
                }
                first = false;
                writeValue(item, sb, depth + 1);
            }
            sb.append(']');
        } else {
            writeString(String.valueOf(value), sb);
        }
    }

    private static void writeString(String s, StringBuilder sb) {
        sb.append('"');
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"' -> sb.append("\\\"");
                case '\\' -> sb.append("\\\\");
                case '\b' -> sb.append("\\b");
                case '\f' -> sb.append("\\f");
                case '\n' -> sb.append("\\n");
                case '\r' -> sb.append("\\r");
                case '\t' -> sb.append("\\t");
                default -> {
                    if (c < 0x20) {
                        sb.append(String.format("\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
                }
            }
        }
        sb.append('"');
    }

    private Object parseValue(int depth) {
        if (depth > MAX_DEPTH) {
            throw new VartaException("INVALID_QUERY", "JSON nesting exceeds max depth " + MAX_DEPTH);
        }
        skipWhitespace();
        if (pos >= input.length()) {
            throw new VartaException("INTERNAL", "unexpected end of JSON");
        }
        char c = input.charAt(pos);
        return switch (c) {
            case '{' -> parseMap(depth + 1);
            case '[' -> parseList(depth + 1);
            case '"' -> parseString();
            case 't' -> parseLiteral("true", Boolean.TRUE);
            case 'f' -> parseLiteral("false", Boolean.FALSE);
            case 'n' -> parseLiteral("null", null);
            default -> parseNumber();
        };
    }

    private Map<String, Object> parseMap(int depth) {
        pos++; // '{'
        skipWhitespace();
        Map<String, Object> map = new LinkedHashMap<>();
        if (pos < input.length() && input.charAt(pos) == '}') {
            pos++;
            return map;
        }
        while (true) {
            skipWhitespace();
            if (pos >= input.length() || input.charAt(pos) != '"') {
                throw new VartaException("INTERNAL", "expected JSON string key at index " + pos);
            }
            String key = parseString();
            skipWhitespace();
            if (pos >= input.length() || input.charAt(pos) != ':') {
                throw new VartaException("INTERNAL", "expected ':' at index " + pos);
            }
            pos++;
            Object val = parseValue(depth);
            map.put(key, val);
            skipWhitespace();
            if (pos >= input.length()) {
                throw new VartaException("INTERNAL", "unterminated JSON object");
            }
            char next = input.charAt(pos++);
            if (next == '}') {
                return map;
            }
            if (next != ',') {
                throw new VartaException("INTERNAL", "expected ',' or '}' at index " + (pos - 1));
            }
        }
    }

    private List<Object> parseList(int depth) {
        pos++; // '['
        skipWhitespace();
        List<Object> list = new ArrayList<>();
        if (pos < input.length() && input.charAt(pos) == ']') {
            pos++;
            return list;
        }
        while (true) {
            list.add(parseValue(depth));
            skipWhitespace();
            if (pos >= input.length()) {
                throw new VartaException("INTERNAL", "unterminated JSON array");
            }
            char next = input.charAt(pos++);
            if (next == ']') {
                return list;
            }
            if (next != ',') {
                throw new VartaException("INTERNAL", "expected ',' or ']' at index " + (pos - 1));
            }
        }
    }

    private String parseString() {
        pos++; // '"'
        StringBuilder sb = new StringBuilder();
        while (pos < input.length()) {
            char c = input.charAt(pos++);
            if (c == '"') {
                return sb.toString();
            }
            if (c == '\\') {
                if (pos >= input.length()) {
                    throw new VartaException("INTERNAL", "unterminated JSON escape");
                }
                char esc = input.charAt(pos++);
                switch (esc) {
                    case '"', '\\', '/' -> sb.append(esc);
                    case 'b' -> sb.append('\b');
                    case 'f' -> sb.append('\f');
                    case 'n' -> sb.append('\n');
                    case 'r' -> sb.append('\r');
                    case 't' -> sb.append('\t');
                    case 'u' -> {
                        if (pos + 4 > input.length()) {
                            throw new VartaException("INTERNAL", "incomplete unicode escape");
                        }
                        String hex = input.substring(pos, pos + 4);
                        pos += 4;
                        sb.append((char) Integer.parseInt(hex, 16));
                    }
                    default -> throw new VartaException("INTERNAL", "invalid escape '\\" + esc + "'");
                }
            } else {
                sb.append(c);
            }
        }
        throw new VartaException("INTERNAL", "unterminated JSON string");
    }

    private Object parseLiteral(String literal, Object value) {
        if (!input.startsWith(literal, pos)) {
            throw new VartaException("INTERNAL", "invalid JSON literal at index " + pos);
        }
        pos += literal.length();
        return value;
    }

    private Number parseNumber() {
        int start = pos;
        if (input.charAt(pos) == '-') {
            pos++;
        }
        boolean isFloat = false;
        while (pos < input.length() && Character.isDigit(input.charAt(pos))) {
            pos++;
        }
        if (pos < input.length() && input.charAt(pos) == '.') {
            isFloat = true;
            pos++;
            while (pos < input.length() && Character.isDigit(input.charAt(pos))) {
                pos++;
            }
        }
        if (pos < input.length() && (input.charAt(pos) == 'e' || input.charAt(pos) == 'E')) {
            isFloat = true;
            pos++;
            if (pos < input.length() && (input.charAt(pos) == '+' || input.charAt(pos) == '-')) {
                pos++;
            }
            while (pos < input.length() && Character.isDigit(input.charAt(pos))) {
                pos++;
            }
        }
        if (pos == start) {
            throw new VartaException("INTERNAL", "unexpected character '" + input.charAt(pos) + "' at index " + pos);
        }
        String numStr = input.substring(start, pos);
        try {
            if (isFloat) {
                return Double.parseDouble(numStr);
            }
            return Long.parseLong(numStr);
        } catch (NumberFormatException e) {
            return Double.parseDouble(numStr);
        }
    }

    private void skipWhitespace() {
        while (pos < input.length()) {
            char c = input.charAt(pos);
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                pos++;
            } else {
                break;
            }
        }
    }
}
