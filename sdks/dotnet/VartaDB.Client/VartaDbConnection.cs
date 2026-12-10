using System;
using System.Collections;
using System.Collections.Generic;
using System.Data;
using System.Data.Common;
using System.Diagnostics.CodeAnalysis;
using System.Linq;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

namespace VartaDB.Client;

/// <summary>ADO.NET <see cref="DbConnection"/> implementation over <see cref="VartaClient"/>.</summary>
public sealed class VartaDbConnection : DbConnection
{
    private string _connectionString = string.Empty;
    private VartaClient? _client;
    private string _database = "default";
    private string _dataSource = string.Empty;
    private QueryLanguage _defaultLanguage = QueryLanguage.Sql;
    private ConnectionState _state = ConnectionState.Closed;

    public VartaDbConnection() { }

    public VartaDbConnection(string connectionString)
    {
        ConnectionString = connectionString;
    }

    [AllowNull]
    public override string ConnectionString
    {
        get => _connectionString;
        set => _connectionString = value ?? string.Empty;
    }

    public override string Database => _database;
    public override string DataSource => _dataSource;
    public override string ServerVersion => "0.1.0-alpha";
    public override ConnectionState State => _state;

    internal VartaClient Client => _client ?? throw new InvalidOperationException("Connection is not open");
    internal QueryLanguage DefaultLanguage => _defaultLanguage;

    public override void Open() => OpenAsync(CancellationToken.None).GetAwaiter().GetResult();

    public override async Task OpenAsync(CancellationToken cancellationToken)
    {
        if (_state == ConnectionState.Open)
        {
            return;
        }
        var kv = ParseConnectionString(_connectionString);
        string server = kv.TryGetValue("server", out var srv) ? srv
            : (kv.TryGetValue("host", out var h) ? h : throw new VartaException("INVALID_QUERY", "Missing Server in connection string"));
        if (!server.StartsWith("https://", StringComparison.OrdinalIgnoreCase) &&
            !server.StartsWith("http://", StringComparison.OrdinalIgnoreCase))
        {
            server = "https://" + server;
        }
        var uri = new Uri(server);
        if (uri.Scheme == "http" && !IsLoopback(uri.Host))
        {
            throw new VartaException("FORBIDDEN", $"Plaintext http prohibited for non-loopback host '{uri.Host}'");
        }

        _dataSource = server;
        _database = kv.TryGetValue("database", out var db) && !string.IsNullOrWhiteSpace(db) ? db.Trim() : "default";
        string? caCert = kv.TryGetValue("cacert", out var ca) ? ca : null;
        int timeoutSec = kv.TryGetValue("timeout", out var ts) && int.TryParse(ts, out var parsed) ? parsed : 30;
        _defaultLanguage = kv.TryGetValue("language", out var l) && l.Equals("vartaql", StringComparison.OrdinalIgnoreCase)
            ? QueryLanguage.VartaQL
            : QueryLanguage.Sql;

        _client = new VartaClient(server, caCert, TimeSpan.FromSeconds(timeoutSec));
        _client.SetDatabase(_database);

        if (kv.TryGetValue("username", out var user) || kv.TryGetValue("user", out user))
        {
            string pass = kv.TryGetValue("password", out var pw) ? pw : string.Empty;
            await _client.LoginAsync(user, pass, cancellationToken).ConfigureAwait(false);
        }
        _state = ConnectionState.Open;
    }

    public override void Close()
    {
        if (_client is not null)
        {
            if (_client.Token is not null)
            {
                try { _client.LogoutAsync().GetAwaiter().GetResult(); } catch { }
            }
            _client.Dispose();
            _client = null;
        }
        _state = ConnectionState.Closed;
    }

    public override void ChangeDatabase(string databaseName)
    {
        _database = string.IsNullOrWhiteSpace(databaseName) ? "default" : databaseName.Trim();
        _client?.SetDatabase(_database);
    }

    protected override DbTransaction BeginDbTransaction(IsolationLevel isolationLevel)
    {
        var tx = Client.BeginTransactionAsync().GetAwaiter().GetResult();
        return new VartaDbTransaction(this, tx);
    }

    protected override DbCommand CreateDbCommand() => new VartaDbCommand(this);

    private static Dictionary<string, string> ParseConnectionString(string cs)
    {
        var map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (string part in cs.Split(';', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
        {
            int idx = part.IndexOf('=');
            if (idx > 0)
            {
                map[part[..idx].Trim()] = part[(idx + 1)..].Trim();
            }
        }
        return map;
    }

    private static bool IsLoopback(string host) =>
        host.Equals("127.0.0.1", StringComparison.OrdinalIgnoreCase) ||
        host.Equals("localhost", StringComparison.OrdinalIgnoreCase) ||
        host == "::1";
}

public sealed class VartaDbTransaction : DbTransaction
{
    private readonly VartaDbConnection _conn;
    internal VartaTransaction Inner { get; }

    internal VartaDbTransaction(VartaDbConnection conn, VartaTransaction inner)
    {
        _conn = conn;
        Inner = inner;
    }

    public override IsolationLevel IsolationLevel => IsolationLevel.RepeatableRead;
    protected override DbConnection DbConnection => _conn;
    public override void Commit() => Inner.CommitAsync().GetAwaiter().GetResult();
    public override void Rollback() => Inner.RollbackAsync().GetAwaiter().GetResult();
}

public sealed class VartaDbParameter : DbParameter
{
    public override DbType DbType { get; set; } = DbType.Object;
    public override ParameterDirection Direction { get; set; } = ParameterDirection.Input;
    public override bool IsNullable { get; set; } = true;
    [AllowNull] public override string ParameterName { get; set; } = string.Empty;
    public override int Size { get; set; }
    [AllowNull] public override string SourceColumn { get; set; } = string.Empty;
    public override bool SourceColumnNullMapping { get; set; }
    public override object? Value { get; set; }
    public override void ResetDbType() => DbType = DbType.Object;
}

public sealed class VartaDbParameterCollection : DbParameterCollection
{
    private readonly List<VartaDbParameter> _items = new();
    public override int Count => _items.Count;
    public override object SyncRoot => ((ICollection)_items).SyncRoot;
    public override int Add(object value) { _items.Add((VartaDbParameter)value); return _items.Count - 1; }
    public override void AddRange(Array values) { foreach (VartaDbParameter p in values) _items.Add(p); }
    public override void Clear() => _items.Clear();
    public override bool Contains(object value) => _items.Contains((VartaDbParameter)value);
    public override bool Contains(string value) => IndexOf(value) >= 0;
    public override void CopyTo(Array array, int index) => ((ICollection)_items).CopyTo(array, index);
    public override IEnumerator GetEnumerator() => _items.GetEnumerator();
    protected override DbParameter GetParameter(int index) => _items[index];
    protected override DbParameter GetParameter(string parameterName) => _items[IndexOf(parameterName)];
    public override int IndexOf(object value) => _items.IndexOf((VartaDbParameter)value);
    public override int IndexOf(string parameterName) => _items.FindIndex(p => string.Equals(p.ParameterName, parameterName, StringComparison.Ordinal));
    public override void Insert(int index, object value) => _items.Insert(index, (VartaDbParameter)value);
    public override void Remove(object value) => _items.Remove((VartaDbParameter)value);
    public override void RemoveAt(int index) => _items.RemoveAt(index);
    public override void RemoveAt(string parameterName) { int i = IndexOf(parameterName); if (i >= 0) _items.RemoveAt(i); }
    protected override void SetParameter(int index, DbParameter value) => _items[index] = (VartaDbParameter)value;
    protected override void SetParameter(string parameterName, DbParameter value) { int i = IndexOf(parameterName); if (i >= 0) _items[i] = (VartaDbParameter)value; }

    internal Dictionary<string, object?> ToDictionary()
    {
        var dict = new Dictionary<string, object?>(_items.Count);
        foreach (var p in _items)
        {
            dict[p.ParameterName] = p.Value is DBNull ? null : p.Value;
        }
        return dict;
    }
}

public sealed class VartaDbCommand : DbCommand
{
    private VartaDbConnection? _conn;
    private VartaDbTransaction? _tx;
    private readonly VartaDbParameterCollection _params = new();

    internal VartaDbCommand(VartaDbConnection conn) => _conn = conn;

    [AllowNull] public override string CommandText { get; set; } = string.Empty;
    public override int CommandTimeout { get; set; } = 30;
    public override CommandType CommandType { get; set; } = CommandType.Text;
    public override bool DesignTimeVisible { get; set; }
    public override UpdateRowSource UpdatedRowSource { get; set; } = UpdateRowSource.None;
    protected override DbConnection? DbConnection { get => _conn; set => _conn = (VartaDbConnection?)value; }
    protected override DbParameterCollection DbParameterCollection => _params;
    protected override DbTransaction? DbTransaction { get => _tx; set => _tx = (VartaDbTransaction?)value; }

    public override void Cancel() { }
    public override void Prepare() { }
    protected override DbParameter CreateDbParameter() => new VartaDbParameter();

    public override int ExecuteNonQuery() => ExecuteNonQueryAsync(CancellationToken.None).GetAwaiter().GetResult();

    public override async Task<int> ExecuteNonQueryAsync(CancellationToken cancellationToken)
    {
        var res = await RunAsync(cancellationToken).ConfigureAwait(false);
        return res.Affected ?? 0;
    }

    public override object? ExecuteScalar()
    {
        using var reader = ExecuteReader();
        return reader.Read() && reader.FieldCount > 0 ? reader.GetValue(0) : null;
    }

    protected override DbDataReader ExecuteDbDataReader(CommandBehavior behavior) =>
        ExecuteDbDataReaderAsync(behavior, CancellationToken.None).GetAwaiter().GetResult();

    protected override async Task<DbDataReader> ExecuteDbDataReaderAsync(CommandBehavior behavior, CancellationToken cancellationToken)
    {
        var res = await RunAsync(cancellationToken).ConfigureAwait(false);
        return new VartaDbDataReader(res.Rows ?? new List<Dictionary<string, JsonElement>>(), res.Affected ?? -1);
    }

    private Task<QueryResponse> RunAsync(CancellationToken ct)
    {
        var c = _conn ?? throw new InvalidOperationException("Command has no connection");
        var p = _params.ToDictionary();
        return _tx is not null
            ? _tx.Inner.QueryAsync(CommandText, p, c.DefaultLanguage, ct)
            : c.Client.QueryAsync(CommandText, p, c.DefaultLanguage, ct);
    }
}

public sealed class VartaDbDataReader : DbDataReader
{
    private readonly List<Dictionary<string, JsonElement>> _rows;
    private readonly List<string> _columns;
    private readonly int _recordsAffected;
    private int _index = -1;
    private bool _closed;

    internal VartaDbDataReader(List<Dictionary<string, JsonElement>> rows, int recordsAffected)
    {
        _rows = rows;
        _recordsAffected = recordsAffected;
        var seen = new HashSet<string>(StringComparer.Ordinal);
        _columns = new List<string>();
        foreach (var r in rows)
        {
            foreach (var k in r.Keys)
            {
                if (seen.Add(k)) _columns.Add(k);
            }
        }
    }

    public override int FieldCount => _columns.Count;
    public override int Depth => 0;
    public override bool HasRows => _rows.Count > 0;
    public override bool IsClosed => _closed;
    public override int RecordsAffected => _recordsAffected;
    public override object this[int ordinal] => GetValue(ordinal);
    public override object this[string name] => GetValue(GetOrdinal(name));

    public override bool Read() => ++_index < _rows.Count;
    public override bool NextResult() => false;
    public override void Close() => _closed = true;
    public override string GetName(int ordinal) => _columns[ordinal];
    public override int GetOrdinal(string name) => _columns.IndexOf(name);
    public override string GetDataTypeName(int ordinal) => "JSON";
    public override Type GetFieldType(int ordinal) => typeof(object);
    public override IEnumerator GetEnumerator() => new DbEnumerator(this);

    public override bool IsDBNull(int ordinal)
    {
        string col = _columns[ordinal];
        return !_rows[_index].TryGetValue(col, out var el) || el.ValueKind == JsonValueKind.Null;
    }

    public override object GetValue(int ordinal)
    {
        string col = _columns[ordinal];
        if (!_rows[_index].TryGetValue(col, out var el) || el.ValueKind == JsonValueKind.Null)
        {
            return DBNull.Value;
        }
        return el.ValueKind switch
        {
            JsonValueKind.String => el.GetString()!,
            JsonValueKind.True => true,
            JsonValueKind.False => false,
            JsonValueKind.Number => el.TryGetInt64(out var l) ? l : el.GetDouble(),
            _ => el.GetRawText(),
        };
    }

    public override bool GetBoolean(int ordinal) => Convert.ToBoolean(GetValue(ordinal));
    public override byte GetByte(int ordinal) => Convert.ToByte(GetValue(ordinal));
    public override long GetBytes(int ordinal, long dataOffset, byte[]? buffer, int bufferOffset, int length) => throw new NotSupportedException();
    public override char GetChar(int ordinal) => Convert.ToChar(GetValue(ordinal));
    public override long GetChars(int ordinal, long dataOffset, char[]? buffer, int bufferOffset, int length) => throw new NotSupportedException();
    public override DateTime GetDateTime(int ordinal) => DateTime.Parse(GetString(ordinal));
    public override decimal GetDecimal(int ordinal) => Convert.ToDecimal(GetValue(ordinal));
    public override double GetDouble(int ordinal) => Convert.ToDouble(GetValue(ordinal));
    public override float GetFloat(int ordinal) => Convert.ToSingle(GetValue(ordinal));
    public override Guid GetGuid(int ordinal) => Guid.Parse(GetString(ordinal));
    public override short GetInt16(int ordinal) => Convert.ToInt16(GetValue(ordinal));
    public override int GetInt32(int ordinal) => Convert.ToInt32(GetValue(ordinal));
    public override long GetInt64(int ordinal) => Convert.ToInt64(GetValue(ordinal));
    public override string GetString(int ordinal) => Convert.ToString(GetValue(ordinal)) ?? string.Empty;
    public override int GetValues(object[] values)
    {
        int n = Math.Min(values.Length, FieldCount);
        for (int i = 0; i < n; i++) values[i] = GetValue(i);
        return n;
    }
}
