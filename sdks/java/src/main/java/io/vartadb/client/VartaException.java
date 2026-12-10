package io.vartadb.client;

/** Exception representing structured VartaDB protocol or transport errors. */
public class VartaException extends RuntimeException {
    private final String code;
    private final String requestId;
    private final int httpStatus;

    public VartaException(String code, String message) {
        this(code, message, "", 0, null);
    }

    public VartaException(String code, String message, String requestId, int httpStatus) {
        this(code, message, requestId, httpStatus, null);
    }

    public VartaException(String code, String message, String requestId, int httpStatus, Throwable cause) {
        super(formatMessage(code, message, requestId), cause);
        this.code = code == null ? "INTERNAL" : code;
        this.requestId = requestId == null ? "" : requestId;
        this.httpStatus = httpStatus;
    }

    private static String formatMessage(String code, String message, String requestId) {
        if (requestId != null && !requestId.isEmpty()) {
            return "VartaError(" + code + "): " + message + " (req=" + requestId + ")";
        }
        return "VartaError(" + code + "): " + message;
    }

    public String getCode() {
        return code;
    }

    public String getRequestId() {
        return requestId;
    }

    public int getHttpStatus() {
        return httpStatus;
    }
}
