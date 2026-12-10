using System;
using System.Collections.Generic;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using VartaDB.Client;

static void AssertTrue(bool cond, string msg)
{
    if (!cond) throw new Exception($"Assertion failed: {msg}");
}

static int FindFreePort()
{
    using var l = new TcpListener(IPAddress.Loopback, 0);
    l.Start();
    return ((IPEndPoint)l.LocalEndpoint).Port;
}

int port = FindFreePort();
string prefix = $"http://127.0.0.1:{port}/";
using var listener = new HttpListener();
listener.Prefixes.Add(prefix);
listener.Start();

string lastDbHeader = "";
var cts = new CancellationTokenSource();
var serverTask = Task.Run(async () =>
{
    while (!cts.IsCancellationRequested)
    {
        HttpListenerContext ctx;
        try { ctx = await listener.GetContextAsync().ConfigureAwait(false); }
        catch { break; }

        lastDbHeader = ctx.Request.Headers["X-Varta-Database"] ?? lastDbHeader;
        string path = ctx.Request.Url?.AbsolutePath ?? "/";
        string method = ctx.Request.HttpMethod;

        string respBody = "{}";
        int status = 200;
        if (method == "GET" && path == "/v1/health")
            respBody = """{"status":"ok","version":"0.1.0-alpha"}""";
        else if (method == "POST" && path == "/v1/auth/login")
            respBody = """{"token":"dotnet-tok","username":"admin"}""";
        else if (method == "POST" && (path == "/v1/query" || path == "/v1/transactions/tx-net-1/query"))
        {
            using var reader = new System.IO.StreamReader(ctx.Request.InputStream, Encoding.UTF8);
            string body = await reader.ReadToEndAsync().ConfigureAwait(false);
            respBody = body.Contains("INSERT", StringComparison.Ordinal)
                ? """{"kind":"mutated","affected":1}"""
                : """{"kind":"rows","rows":[{"_id":"u1","age":30},{"_id":"u2","age":null}],"total_rows":2}""";
        }
        else if (method == "POST" && path == "/v1/transactions")
            respBody = """{"transaction_id":"tx-net-1"}""";
        else if (method == "POST" && path == "/v1/transactions/tx-net-1/commit")
            respBody = """{"commit_seq":88}""";
        else if (method == "GET" && path == "/v1/databases")
            respBody = """{"databases":[{"name":"default","is_default":true,"collection_count":1,"commit_seq":88,"ready":true}]}""";
        else if (method == "GET" && path == "/v1/ready")
        {
            try { await Task.Delay(150, cts.Token).ConfigureAwait(false); } catch (OperationCanceledException) { }
            respBody = """{"status":"ok","version":"0.1.0-alpha"}""";
        }
        else if (method == "POST" && path == "/v1/auth/logout")
            status = 204;
        else
        {
            status = 403;
            respBody = """{"code":"FORBIDDEN","message":"denied","request_id":"req-net-err"}""";
        }

        try
        {
            ctx.Response.StatusCode = status;
            if (status != 204)
            {
                ctx.Response.ContentType = "application/json";
                byte[] bytes = Encoding.UTF8.GetBytes(respBody);
                ctx.Response.ContentLength64 = bytes.Length;
                await ctx.Response.OutputStream.WriteAsync(bytes).ConfigureAwait(false);
            }
            ctx.Response.Close();
        }
        catch (ObjectDisposedException) { }
        catch (HttpListenerException) { }
    }
});

try
{
    string baseUrl = $"http://127.0.0.1:{port}";
    using var client = new VartaClient(baseUrl, timeout: TimeSpan.FromSeconds(5));
    client.SetDatabase("finance");

    // 1. Negative: query without login fails closed locally.
    bool caughtUnauth = false;
    try { await client.QueryAsync("users.take(1)"); }
    catch (VartaException ex) { caughtUnauth = ex.Code == "UNAUTHENTICATED"; }
    AssertTrue(caughtUnauth, "expected UNAUTHENTICATED before login");

    // 2. Direct VartaClient flow.
    var h = await client.HealthAsync();
    AssertTrue(h.Status == "ok", "HealthAsync ok");

    await client.LoginAsync("admin", "secret");
    var q = await client.QueryAsync("SELECT _id, age FROM users WHERE age >= $1",
        new Dictionary<string, object?> { ["$1"] = 18 }, QueryLanguage.Sql);
    AssertTrue(q.TotalRows == 2 && lastDbHeader == "finance", "QueryAsync + X-Varta-Database");

    await using (var tx = await client.BeginTransactionAsync())
    {
        var seq = await tx.CommitAsync("req-net-1");
        AssertTrue(seq == 88, "CommitAsync seq 88");
    }

    var dbs = await client.ListDatabasesAsync();
    AssertTrue(dbs.Count == 1 && dbs[0].Name == "default", "ListDatabasesAsync");

    bool caughtForbidden = false;
    try { await client.CreateDatabaseAsync("forbidden"); }
    catch (VartaException ex) { caughtForbidden = ex.Code == "FORBIDDEN" && ex.RequestId == "req-net-err"; }
    AssertTrue(caughtForbidden, "FORBIDDEN error decoded");

    await client.LogoutAsync();
    AssertTrue(client.Token is null, "token cleared on logout");

    // 3. ADO.NET DbConnection + DbCommand + DbDataReader flow.
    await using var dbConn = new VartaDbConnection($"Server={baseUrl};Database=crm;Username=admin;Password=secret;Language=sql");
    await dbConn.OpenAsync();
    await using var cmd = dbConn.CreateCommand();
    cmd.CommandText = "SELECT _id, age FROM users";
    await using var reader = await cmd.ExecuteReaderAsync();
    AssertTrue(await reader.ReadAsync(), "ADO reader row 1");
    AssertTrue(reader.GetString(0) == "u1" && reader.GetInt32(1) == 30, "ADO row 1 values");
    AssertTrue(await reader.ReadAsync(), "ADO reader row 2");
    AssertTrue(reader.IsDBNull(1), "ADO row 2 DBNull");

    using var txAdo = dbConn.BeginTransaction();
    await using var cmdIns = dbConn.CreateCommand();
    cmdIns.Transaction = txAdo;
    cmdIns.CommandText = "INSERT INTO users (_id) VALUES ('u3')";
    AssertTrue(await cmdIns.ExecuteNonQueryAsync() == 1, "ADO ExecuteNonQuery affected");
    txAdo.Commit();
    AssertTrue(lastDbHeader == "crm", "ADO Database header");

    // 4. Timeout -> DEADLINE_EXCEEDED.
    using var fastClient = new VartaClient(baseUrl, timeout: TimeSpan.FromMilliseconds(35));
    bool caughtTimeout = false;
    try { await fastClient.ReadyAsync(); }
    catch (VartaException ex) { caughtTimeout = ex.Code == "DEADLINE_EXCEEDED"; }
    AssertTrue(caughtTimeout, "expected DEADLINE_EXCEEDED");

    Console.WriteLine("VartaDB.Client (.NET 8 + ADO.NET) tests: ALL PASS");
}
finally
{
    cts.Cancel();
    listener.Stop();
    await serverTask.ConfigureAwait(false);
}
