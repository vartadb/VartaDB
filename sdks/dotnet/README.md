# VartaDB C# / .NET 8 Connector (`sdks/dotnet`)

Zero-dependency TLS-1.3-first .NET 8 connector (`VartaClient`) plus standard ADO.NET provider (`VartaDbConnection`, `VartaDbCommand`, `VartaDbDataReader`, `VartaDbTransaction`).

## Features

- Enforces TLS 1.3 / 1.2 with custom PEM CA validation (`caCertPath`)
- Native async `VartaClient` covering `/v1/health`, `/v1/ready`, `/v1/capabilities`, `/v1/auth/login|logout`, `/v1/query` (`vartaql` & `sql`), `/v1/transactions`, `/v1/idempotency`, `/v1/cdc`, and `/v1/databases` (`X-Varta-Database`)
- Full ADO.NET `DbConnection` provider for seamless C# integration
- Maps HTTP timeouts and cancellation tokens to `VartaException` (`Code == "DEADLINE_EXCEEDED"`)

## Quick Usage (ADO.NET)

```csharp
using VartaDB.Client;

await using var conn = new VartaDbConnection(
    "Server=https://127.0.0.1:7443;Database=default;Username=admin;Password=secret;CaCert=/path/to/server.crt;Language=sql");
await conn.OpenAsync();

await using var cmd = conn.CreateCommand();
cmd.CommandText = "SELECT _id, name FROM users WHERE age >= $1";
var p = cmd.CreateParameter();
p.ParameterName = "$1";
p.Value = 21;
cmd.Parameters.Add(p);

await using var reader = await cmd.ExecuteReaderAsync();
while (await reader.ReadAsync())
{
    Console.WriteLine($"{reader.GetString(0)}: {reader.GetString(1)}");
}
```

## Run Tests

```sh
dotnet run --project sdks/dotnet/VartaDB.Client.Tests/VartaDB.Client.Tests.csproj
```
