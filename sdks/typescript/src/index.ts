export type QueryLanguage = "vartaql" | "sql";

export interface StatusResponse {
  status: string;
  version: string;
}

export interface LoginResponse {
  token: string;
  username: string;
}

export type QueryResponse =
  | { kind: "rows"; rows: Record<string, unknown>[]; total_rows: number }
  | { kind: "mutated"; affected: number }
  | { kind: "explain"; plan: string };

export interface CdcEvent {
  seq: number;
  collection: string;
  id: string;
  op: "put" | "delete";
  doc?: Record<string, unknown>;
}

export interface CdcResponse {
  events: CdcEvent[];
  latest_seq: number;
}

export class VartaError extends Error {
  constructor(
    public readonly code: string,
    message: string,
    public readonly requestId: string = "",
    public readonly status: number = 0
  ) {
    super(`VartaError(${code}): ${message}`);
  }
}

export class VartaClient {
  private readonly baseUrl: string;
  private token: string | null = null;

  constructor(baseUrl: string) {
    this.baseUrl = baseUrl.replace(/\/+$/, "");
  }

  private async request<T>(
    method: string,
    path: string,
    body?: unknown,
    auth: boolean = true,
    signal?: AbortSignal
  ): Promise<T> {
    const headers: Record<string, string> = { Accept: "application/json" };
    if (body !== undefined) {
      headers["Content-Type"] = "application/json";
    }
    if (auth) {
      if (!this.token) {
        throw new VartaError("UNAUTHENTICATED", "client is not logged in");
      }
      headers["Authorization"] = `Bearer ${this.token}`;
    }

    let resp: Response;
    try {
      resp = await fetch(`${this.baseUrl}${path}`, {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal,
      });
    } catch (err) {
      if (err instanceof Error && err.name === "AbortError") {
        throw new VartaError("DEADLINE_EXCEEDED", "request cancelled or timed out");
      }
      throw err;
    }

    if (!resp.ok) {
      const text = await resp.text();
      try {
        const parsed = JSON.parse(text) as {
          code?: string;
          message?: string;
          request_id?: string;
        };
        throw new VartaError(
          parsed.code ?? "INTERNAL",
          parsed.message ?? text,
          parsed.request_id ?? "",
          resp.status
        );
      } catch (e) {
        if (e instanceof VartaError) throw e;
        throw new VartaError("INTERNAL", text, "", resp.status);
      }
    }

    if (resp.status === 204) {
      return undefined as T;
    }
    const ctype = resp.headers.get("content-type") ?? "";
    if (ctype.includes("application/json")) {
      return (await resp.json()) as T;
    }
    return (await resp.text()) as T;
  }

  health(): Promise<StatusResponse> {
    return this.request<StatusResponse>("GET", "/v1/health", undefined, false);
  }

  ready(): Promise<StatusResponse> {
    return this.request<StatusResponse>("GET", "/v1/ready", undefined, false);
  }

  metrics(): Promise<string> {
    return this.request<string>("GET", "/v1/metrics", undefined, false);
  }

  async login(username: string, password: string): Promise<LoginResponse> {
    const out = await this.request<LoginResponse>(
      "POST",
      "/v1/auth/login",
      { username, password },
      false
    );
    this.token = out.token;
    return out;
  }

  async logout(): Promise<void> {
    await this.request<void>("POST", "/v1/auth/logout");
    this.token = null;
  }

  query(
    vql: string,
    params: Record<string, unknown> = {},
    language: QueryLanguage = "vartaql",
    signal?: AbortSignal
  ): Promise<QueryResponse> {
    return this.request<QueryResponse>(
      "POST",
      "/v1/query",
      { vql, params, language },
      true,
      signal
    );
  }

  async beginTransaction(): Promise<string> {
    const out = await this.request<{ transaction_id: string }>(
      "POST",
      "/v1/transactions"
    );
    return out.transaction_id;
  }

  txnQuery(
    txnId: string,
    vql: string,
    params: Record<string, unknown> = {},
    language: QueryLanguage = "vartaql",
    signal?: AbortSignal
  ): Promise<QueryResponse> {
    return this.request<QueryResponse>(
      "POST",
      `/v1/transactions/${txnId}/query`,
      { vql, params, language },
      true,
      signal
    );
  }

  async commitTransaction(
    txnId: string,
    requestId?: string
  ): Promise<number> {
    const out = await this.request<{ commit_seq: number }>(
      "POST",
      `/v1/transactions/${txnId}/commit`,
      requestId ? { request_id: requestId } : {}
    );
    return out.commit_seq;
  }

  rollbackTransaction(txnId: string): Promise<void> {
    return this.request<void>("POST", `/v1/transactions/${txnId}/rollback`);
  }

  async lookupRequestId(requestId: string): Promise<number | null> {
    const out = await this.request<{ commit_seq: number | null }>(
      "GET",
      `/v1/idempotency/${encodeURIComponent(requestId)}`
    );
    return out.commit_seq;
  }

  cdcSince(afterSeq: number = 0, limit: number = 100): Promise<CdcResponse> {
    return this.request<CdcResponse>(
      "GET",
      `/v1/cdc?after_seq=${afterSeq}&limit=${limit}`
    );
  }
}
