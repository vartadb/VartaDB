using System;

namespace VartaDB.Client;

/// <summary>Structured error thrown by VartaDB client and ADO.NET providers.</summary>
public sealed class VartaException : Exception
{
    public string Code { get; }
    public string RequestId { get; }
    public int HttpStatus { get; }

    public VartaException(string code, string message, string requestId = "", int httpStatus = 0, Exception? inner = null)
        : base(string.IsNullOrEmpty(requestId)
            ? $"VartaError({code}): {message}"
            : $"VartaError({code}): {message} (req={requestId})", inner)
    {
        Code = code;
        RequestId = requestId;
        HttpStatus = httpStatus;
    }
}
