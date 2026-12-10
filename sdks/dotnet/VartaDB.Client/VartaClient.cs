using System;
using System.Collections.Generic;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.Security;
using System.Security.Authentication;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace VartaDB.Client;

/// <summary>
/// Thread-safe TLS-1.3-first .NET 8 client connector for the VartaDB <c>/v1</c> HTTP JSON API.
/// </summary>
public sealed class VartaClient : IDisposable
{
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNameCaseInsensitive = true,
    };

    private readonly string _baseUrl;
    private readonly HttpClient _http;
    private readonly bool _ownsHttpClient;
    private readonly object _stateLock = new();
    private string? _token;
    private string? _database;

    public VartaClient(string baseUrl, string? caCertPath = null, TimeSpan? timeout = null, HttpMessageHandler? customHandler = null)
    {
        if (string.IsNullOrWhiteSpace(baseUrl))
        {
            throw new VartaException("INVALID_QUERY", "baseUrl must not be empty");
        }
        _baseUrl = baseUrl.Trim().TrimEnd('/');

        if (customHandler is not null)
        {
            _http = new HttpClient(customHandler, disposeHandler: false)
            {
                Timeout = timeout ?? TimeSpan.FromSeconds(30),
            };
            _ownsHttpClient = true;
            return;
        }

        var handler = new SocketsHttpHandler
        {
            SslOptions = new SslClientAuthenticationOptions
            {
                EnabledSslProtocols = SslProtocols.Tls13 | SslProtocols.Tls12,
            },
            PooledConnectionLifetime = TimeSpan.FromMinutes(2),
        };

        if (!string.IsNullOrWhiteSpace(caCertPath))
        {
            var customRoots = new X509Certificate2Collection();
            customRoots.ImportFromPemFile(caCertPath);
            handler.SslOptions.RemoteCertificateValidationCallback = (_, cert, _, errors) =>
            {
                if (errors == SslPolicyErrors.None)
                {
                    return true;
                }
                if (cert is null)
                {
                    return false;
                }
                using var chain = new X509Chain();
                chain.ChainPolicy.TrustMode = X509ChainTrustMode.CustomRootTrust;
                chain.ChainPolicy.CustomTrustStore.AddRange(customRoots);
                chain.ChainPolicy.RevocationMode = X509RevocationMode.NoCheck;
                using var cert2 = new X509Certificate2(cert);
                return chain.Build(cert2);
            };
        }

        _http = new HttpClient(handler, disposeHandler: true)
        {
            Timeout = timeout ?? TimeSpan.FromSeconds(30),
        };
        _ownsHttpClient = true;
    }

    public void SetDatabase(string? database)
    {
        lock (_stateLock)
        {
            _database = string.IsNullOrWhiteSpace(database) ? null : database.Trim();
        }
    }

    public string? Database
    {
        get { lock (_stateLock) { return _database; } }
    }

    public string? Token
    {
        get { lock (_stateLock) { return _token; } }
    }

    public Task<StatusResponse> HealthAsync(CancellationToken ct = default) =>
        RequestJsonAsync<StatusResponse>(HttpMethod.Get, "/v1/health", null, auth: false, ct);

    public Task<StatusResponse> ReadyAsync(CancellationToken ct = default) =>
        RequestJsonAsync<StatusResponse>(HttpMethod.Get, "/v1/ready", null, auth: false, ct);

    public Task<string> MetricsAsync(CancellationToken ct = default) =>
        RequestRawAsync(HttpMethod.Get, "/v1/metrics", null, auth: false, ct);

    public Task<CapabilitiesResponse> CapabilitiesAsync(CancellationToken ct = default) =>
        RequestJsonAsync<CapabilitiesResponse>(HttpMethod.Get, "/v1/capabilities", null, auth: false, ct);

    public async Task<LoginResponse> LoginAsync(string username, string password, CancellationToken ct = default)
    {
        var resp = await RequestJsonAsync<LoginResponse>(
            HttpMethod.Post,
            "/v1/auth/login",
            new { username, password },
            auth: false,
            ct
        ).ConfigureAwait(false);
        lock (_stateLock)
        {
            _token = resp.Token;
        }
        return resp;
    }

    public async Task LogoutAsync(CancellationToken ct = default)
    {
        await RequestRawAsync(HttpMethod.Post, "/v1/auth/logout", null, auth: true, ct).ConfigureAwait(false);
        lock (_stateLock)
        {
            _token = null;
        }
    }

    public Task<QueryResponse> QueryAsync(
        string statement,
        IDictionary<string, object?>? parameters = null,
        QueryLanguage language = QueryLanguage.VartaQL,
        CancellationToken ct = default)
    {
        var body = new Dictionary<string, object?>
        {
            ["vql"] = statement,
            ["params"] = parameters ?? new Dictionary<string, object?>(),
            ["language"] = language.ToWireValue(),
        };
        return RequestJsonAsync<QueryResponse>(HttpMethod.Post, "/v1/query", body, auth: true, ct);
    }

    public async Task<VartaTransaction> BeginTransactionAsync(CancellationToken ct = default)
    {
        using var doc = await RequestJsonDocAsync(HttpMethod.Post, "/v1/transactions", null, auth: true, ct).ConfigureAwait(false);
        string txnId = doc.RootElement.GetProperty("transaction_id").GetString()
            ?? throw new VartaException("INTERNAL", "beginTransaction missing transaction_id");
        return new VartaTransaction(this, txnId);
    }

    public Task<QueryResponse> TxnQueryAsync(
        string transactionId,
        string statement,
        IDictionary<string, object?>? parameters = null,
        QueryLanguage language = QueryLanguage.VartaQL,
        CancellationToken ct = default)
    {
        var body = new Dictionary<string, object?>
        {
            ["vql"] = statement,
            ["params"] = parameters ?? new Dictionary<string, object?>(),
            ["language"] = language.ToWireValue(),
        };
        return RequestJsonAsync<QueryResponse>(
            HttpMethod.Post,
            $"/v1/transactions/{Uri.EscapeDataString(transactionId)}/query",
            body,
            auth: true,
            ct);
    }

    public async Task<ulong> CommitTransactionAsync(string transactionId, string? requestId = null, CancellationToken ct = default)
    {
        object body = string.IsNullOrEmpty(requestId) ? new { } : new { request_id = requestId };
        using var doc = await RequestJsonDocAsync(
            HttpMethod.Post,
            $"/v1/transactions/{Uri.EscapeDataString(transactionId)}/commit",
            body,
            auth: true,
            ct).ConfigureAwait(false);
        return doc.RootElement.GetProperty("commit_seq").GetUInt64();
    }

    public Task RollbackTransactionAsync(string transactionId, CancellationToken ct = default) =>
        RequestRawAsync(HttpMethod.Post, $"/v1/transactions/{Uri.EscapeDataString(transactionId)}/rollback", null, auth: true, ct);

    public async Task<ulong?> LookupRequestIdAsync(string requestId, CancellationToken ct = default)
    {
        using var doc = await RequestJsonDocAsync(
            HttpMethod.Get,
            $"/v1/idempotency/{Uri.EscapeDataString(requestId)}",
            null,
            auth: true,
            ct).ConfigureAwait(false);
        var prop = doc.RootElement.GetProperty("commit_seq");
        return prop.ValueKind == JsonValueKind.Null ? null : prop.GetUInt64();
    }

    public Task<CdcResponse> CdcSinceAsync(ulong afterSeq = 0, int limit = 100, CancellationToken ct = default) =>
        RequestJsonAsync<CdcResponse>(HttpMethod.Get, $"/v1/cdc?after_seq={afterSeq}&limit={limit}", null, auth: true, ct);

    public async Task<List<DatabaseInfo>> ListDatabasesAsync(CancellationToken ct = default)
    {
        using var doc = await RequestJsonDocAsync(HttpMethod.Get, "/v1/databases", null, auth: true, ct).ConfigureAwait(false);
        if (!doc.RootElement.TryGetProperty("databases", out var arr))
        {
            return new List<DatabaseInfo>();
        }
        return JsonSerializer.Deserialize<List<DatabaseInfo>>(arr.GetRawText(), JsonOptions) ?? new List<DatabaseInfo>();
    }

    public Task<DatabaseInfo> CreateDatabaseAsync(string name, CancellationToken ct = default) =>
        RequestJsonAsync<DatabaseInfo>(HttpMethod.Post, "/v1/databases", new { name }, auth: true, ct);

    public Task DeleteDatabaseAsync(string name, CancellationToken ct = default) =>
        RequestRawAsync(HttpMethod.Delete, $"/v1/databases/{Uri.EscapeDataString(name)}", null, auth: true, ct);

    private async Task<T> RequestJsonAsync<T>(HttpMethod method, string path, object? body, bool auth, CancellationToken ct)
    {
        string raw = await RequestRawAsync(method, path, body, auth, ct).ConfigureAwait(false);
        return JsonSerializer.Deserialize<T>(raw, JsonOptions)
            ?? throw new VartaException("INTERNAL", $"Failed to decode JSON response for {path}");
    }

    private async Task<JsonDocument> RequestJsonDocAsync(HttpMethod method, string path, object? body, bool auth, CancellationToken ct)
    {
        string raw = await RequestRawAsync(method, path, body, auth, ct).ConfigureAwait(false);
        return JsonDocument.Parse(raw);
    }

    private async Task<string> RequestRawAsync(HttpMethod method, string path, object? body, bool auth, CancellationToken ct)
    {
        using var req = new HttpRequestMessage(method, _baseUrl + path);
        req.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/json"));

        string? token;
        string? database;
        lock (_stateLock)
        {
            token = _token;
            database = _database;
        }

        if (auth)
        {
            if (string.IsNullOrEmpty(token))
            {
                throw new VartaException("UNAUTHENTICATED", "client is not logged in");
            }
            req.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
        }
        if (!string.IsNullOrEmpty(database) && database != "default")
        {
            req.Headers.TryAddWithoutValidation("X-Varta-Database", database);
        }

        if (body is not null)
        {
            string json = JsonSerializer.Serialize(body, JsonOptions);
            req.Content = new StringContent(json, Encoding.UTF8, "application/json");
        }

        HttpResponseMessage resp;
        try
        {
            resp = await _http.SendAsync(req, ct).ConfigureAwait(false);
        }
        catch (OperationCanceledException ex)
        {
            throw new VartaException("DEADLINE_EXCEEDED", "request timed out or cancelled", inner: ex);
        }
        catch (HttpRequestException ex)
        {
            throw new VartaException("STORAGE_ERROR", $"transport error: {ex.Message}", inner: ex);
        }

        using (resp)
        {
            string raw = await resp.Content.ReadAsStringAsync(ct).ConfigureAwait(false);
            int status = (int)resp.StatusCode;
            if (!resp.IsSuccessStatusCode)
            {
                try
                {
                    using var errDoc = JsonDocument.Parse(raw);
                    if (errDoc.RootElement.TryGetProperty("code", out var codeEl))
                    {
                        string code = codeEl.GetString() ?? "INTERNAL";
                        string msg = errDoc.RootElement.TryGetProperty("message", out var msgEl) ? (msgEl.GetString() ?? raw) : raw;
                        string reqId = errDoc.RootElement.TryGetProperty("request_id", out var reqEl) ? (reqEl.GetString() ?? "") : "";
                        throw new VartaException(code, msg, reqId, status);
                    }
                }
                catch (JsonException)
                {
                    // Fallback below
                }
                throw new VartaException("INTERNAL", raw, "", status);
            }
            return raw;
        }
    }

    public void Dispose()
    {
        if (_ownsHttpClient)
        {
            _http.Dispose();
        }
    }
}

/// <summary>Scoped MVCC transaction handle with <see cref="IAsyncDisposable"/> rollback safety.</summary>
public sealed class VartaTransaction : IAsyncDisposable
{
    private readonly VartaClient _client;
    private bool _closed;

    public string TransactionId { get; }

    internal VartaTransaction(VartaClient client, string transactionId)
    {
        _client = client;
        TransactionId = transactionId;
    }

    public Task<QueryResponse> QueryAsync(
        string statement,
        IDictionary<string, object?>? parameters = null,
        QueryLanguage language = QueryLanguage.VartaQL,
        CancellationToken ct = default) =>
        _client.TxnQueryAsync(TransactionId, statement, parameters, language, ct);

    public async Task<ulong> CommitAsync(string? requestId = null, CancellationToken ct = default)
    {
        ulong seq = await _client.CommitTransactionAsync(TransactionId, requestId, ct).ConfigureAwait(false);
        _closed = true;
        return seq;
    }

    public async Task RollbackAsync(CancellationToken ct = default)
    {
        if (!_closed)
        {
            await _client.RollbackTransactionAsync(TransactionId, ct).ConfigureAwait(false);
            _closed = true;
        }
    }

    public async ValueTask DisposeAsync()
    {
        if (!_closed)
        {
            try
            {
                await RollbackAsync().ConfigureAwait(false);
            }
            catch
            {
                // Best-effort cleanup on dispose
            }
        }
    }
}
