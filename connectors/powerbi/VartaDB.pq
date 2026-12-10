// Power Query M Custom Connector for VartaDB (/v1 HTTPS JSON API)
section VartaDB;

[DataSource.Kind="VartaDB", Publish="VartaDB.Publish"]
shared VartaDB.Contents = (serverUrl as text, optional database as text) as table =>
    let
        cleanBase = ValidateBaseUrl(serverUrl),
        dbName = if database = null or Text.Trim(database) = "" then "default" else Text.Trim(database),
        token = Authenticate(cleanBase),
        catalog = GetJson(cleanBase, "/v1/catalog", token, dbName),
        collections = catalog[collections],
        navRows = List.Transform(collections, (col) =>
            let
                colName = col[name],
                dataFn = () => FetchCollection(cleanBase, colName, token, dbName)
            in
                [
                    Name = colName,
                    Key = colName,
                    Data = dataFn(),
                    ItemKind = "Table",
                    ItemName = "Table",
                    IsLeaf = true
                ]
        ),
        navTable = Table.FromRecords(navRows),
        withKey = Table.AddKey(navTable, {"Key"}, true)
    in
        Table.ToNavigationTable(withKey, {"Key"}, "Name", "Data", "ItemKind", "ItemName", "IsLeaf");

[DataSource.Kind="VartaDB"]
shared VartaDB.Query = (serverUrl as text, statement as text, optional language as text, optional database as text) as table =>
    let
        cleanBase = ValidateBaseUrl(serverUrl),
        dbName = if database = null or Text.Trim(database) = "" then "default" else Text.Trim(database),
        lang = if language = null then "sql" else Text.Lower(Text.Trim(language)),
        token = Authenticate(cleanBase),
        payload = Json.FromValue([vql = statement, params = [], language = lang]),
        resp = PostJson(cleanBase, "/v1/query", payload, token, dbName),
        rows = if resp[kind] = "rows" then resp[rows] else {},
        tbl = if List.IsEmpty(rows) then #table({}, {}) else Table.FromRecords(rows)
    in
        tbl;

ValidateBaseUrl = (serverUrl as text) as text =>
    let
        trimmed = Text.TrimEnd(Text.Trim(serverUrl), "/"),
        isHttps = Text.StartsWith(Text.Lower(trimmed), "https://"),
        isLoopback = Text.StartsWith(Text.Lower(trimmed), "http://127.0.0.1")
            or Text.StartsWith(Text.Lower(trimmed), "http://localhost"),
        verified = if isHttps or isLoopback then trimmed else error "Plaintext HTTP is prohibited for non-loopback VartaDB servers. Use https://."
    in
        verified;

Authenticate = (cleanBase as text) as text =>
    let
        creds = Extension.CurrentCredential(),
        body = Json.FromValue([username = creds[Username], password = creds[Password]]),
        resp = PostJson(cleanBase, "/v1/auth/login", body, null, "default")
    in
        resp[token];

FetchCollection = (cleanBase as text, collection as text, token as text, dbName as text) as table =>
    let
        stmt = collection & ".take(10000)",
        payload = Json.FromValue([vql = stmt, params = [], language = "vartaql"]),
        resp = PostJson(cleanBase, "/v1/query", payload, token, dbName),
        rows = if resp[kind] = "rows" then resp[rows] else {}
    in
        if List.IsEmpty(rows) then #table({}, {}) else Table.FromRecords(rows);

BuildHeaders = (token as nullable text, dbName as text) as record =>
    let
        base = [#"Accept" = "application/json", #"Content-Type" = "application/json"],
        withAuth = if token <> null then Record.AddField(base, "Authorization", "Bearer " & token) else base,
        withDb = if dbName <> "default" then Record.AddField(withAuth, "X-Varta-Database", dbName) else withAuth
    in
        withDb;

GetJson = (cleanBase as text, path as text, token as nullable text, dbName as text) as any =>
    let
        raw = Web.Contents(cleanBase & path, [Headers = BuildHeaders(token, dbName), ManualCredentials = true])
    in
        Json.Document(raw);

PostJson = (cleanBase as text, path as text, payload as binary, token as nullable text, dbName as text) as any =>
    let
        raw = Web.Contents(cleanBase & path, [Headers = BuildHeaders(token, dbName), Content = payload, ManualCredentials = true])
    in
        Json.Document(raw);

VartaDB = [
    TestConnection = (dataSourcePath) =>
        let
            json = Json.Document(dataSourcePath),
            serverUrl = json[serverUrl]
        in
            { "VartaDB.Contents", serverUrl },
    Authentication = [
        UsernamePassword = [
            UsernameLabel = "Username",
            PasswordLabel = "Password"
        ]
    ],
    Label = "VartaDB"
];

VartaDB.Publish = [
    Beta = true,
    Category = "Database",
    ButtonText = { "VartaDB", "Connect to VartaDB" },
    LearnMoreUrl = "https://github.com/vartadb/VartaDB"
];
