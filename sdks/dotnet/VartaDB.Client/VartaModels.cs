using System.Collections.Generic;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace VartaDB.Client;

public enum QueryLanguage
{
    VartaQL,
    Sql,
}

public static class QueryLanguageExtensions
{
    public static string ToWireValue(this QueryLanguage lang) => lang switch
    {
        QueryLanguage.VartaQL => "vartaql",
        QueryLanguage.Sql => "sql",
        _ => throw new VartaException("INVALID_QUERY", $"Unsupported query language '{lang}'"),
    };
}

public sealed record StatusResponse(
    [property: JsonPropertyName("status")] string Status,
    [property: JsonPropertyName("version")] string Version
);

public sealed record LoginResponse(
    [property: JsonPropertyName("token")] string Token,
    [property: JsonPropertyName("username")] string Username
);

public sealed record CapabilitiesResponse(
    [property: JsonPropertyName("api_version")] string ApiVersion,
    [property: JsonPropertyName("engine_version")] string EngineVersion,
    [property: JsonPropertyName("languages")] List<string> Languages,
    [property: JsonPropertyName("catalog_discovery")] bool CatalogDiscovery,
    [property: JsonPropertyName("metrics")] bool Metrics,
    [property: JsonPropertyName("cdc_stream")] bool CdcStream,
    [property: JsonPropertyName("max_result_rows")] int MaxResultRows,
    [property: JsonPropertyName("multi_database")] bool MultiDatabase
);

public sealed record QueryResponse(
    [property: JsonPropertyName("kind")] string Kind,
    [property: JsonPropertyName("rows")] List<Dictionary<string, JsonElement>>? Rows,
    [property: JsonPropertyName("total_rows")] int? TotalRows,
    [property: JsonPropertyName("affected")] int? Affected,
    [property: JsonPropertyName("plan")] string? Plan
);

public sealed record CdcEvent(
    [property: JsonPropertyName("seq")] ulong Seq,
    [property: JsonPropertyName("collection")] string Collection,
    [property: JsonPropertyName("id")] string Id,
    [property: JsonPropertyName("op")] string Op,
    [property: JsonPropertyName("doc")] Dictionary<string, JsonElement>? Doc
);

public sealed record CdcResponse(
    [property: JsonPropertyName("events")] List<CdcEvent> Events,
    [property: JsonPropertyName("latest_seq")] ulong LatestSeq
);

public sealed record DatabaseInfo(
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("is_default")] bool IsDefault,
    [property: JsonPropertyName("collection_count")] int CollectionCount,
    [property: JsonPropertyName("commit_seq")] ulong CommitSeq,
    [property: JsonPropertyName("ready")] bool Ready
);
