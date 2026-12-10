<?php

declare(strict_types=1);

namespace VartaDB;

use JsonException;

/**
 * TLS-1.3-first synchronous PHP 8.1+ connector for the VartaDB `/v1` HTTP JSON API.
 */
final class VartaClient
{
    private string $baseUrl;
    private ?string $caCertPath;
    private float $timeoutSeconds;
    private ?string $token = null;
    private ?string $database = null;

    /** @var callable|null */
    private $transport;

    public function __construct(
        string $baseUrl,
        ?string $caCertPath = null,
        float $timeoutSeconds = 30.0,
        ?callable $transport = null
    ) {
        $trimmed = rtrim(trim($baseUrl), '/');
        if ($trimmed === '') {
            throw new VartaException('INVALID_QUERY', 'baseUrl cannot be empty');
        }
        if ($timeoutSeconds <= 0.0) {
            throw new VartaException('INVALID_QUERY', 'timeoutSeconds must be positive');
        }
        $this->baseUrl = $trimmed;
        $this->caCertPath = $caCertPath;
        $this->timeoutSeconds = $timeoutSeconds;
        $this->transport = $transport;
    }

    public function setDatabase(?string $database): void
    {
        $this->database = $database !== null ? trim($database) : null;
    }

    public function getDatabase(): ?string
    {
        return $this->database;
    }

    public function getToken(): ?string
    {
        return $this->token;
    }

    /** @return array<string, mixed> */
    public function health(): array
    {
        return $this->requestJson('GET', '/v1/health', null, false);
    }

    /** @return array<string, mixed> */
    public function ready(): array
    {
        return $this->requestJson('GET', '/v1/ready', null, false);
    }

    public function metrics(): string
    {
        return $this->requestRaw('GET', '/v1/metrics', null, false);
    }

    /** @return array<string, mixed> */
    public function capabilities(): array
    {
        return $this->requestJson('GET', '/v1/capabilities', null, false);
    }

    /** @return array<string, mixed> */
    public function login(string $username, string $password): array
    {
        $resp = $this->requestJson(
            'POST',
            '/v1/auth/login',
            ['username' => $username, 'password' => $password],
            false
        );
        if (!isset($resp['token']) || !is_string($resp['token']) || $resp['token'] === '') {
            throw new VartaException('INTERNAL', 'login response missing bearer token');
        }
        $this->token = $resp['token'];
        return $resp;
    }

    public function logout(): void
    {
        $this->requestRaw('POST', '/v1/auth/logout', null, true);
        $this->token = null;
    }

    /**
     * @param array<string, mixed> $params
     * @return array<string, mixed>
     */
    public function query(string $statement, array $params = [], string $language = 'vartaql'): array
    {
        $lang = self::validateLanguage($language);
        return $this->requestJson(
            'POST',
            '/v1/query',
            [
                'vql' => $statement,
                'params' => $params === [] ? (object) [] : $params,
                'language' => $lang,
            ],
            true
        );
    }

    public function beginTransaction(): Transaction
    {
        $resp = $this->requestJson('POST', '/v1/transactions', null, true);
        $txnId = (string) ($resp['transaction_id'] ?? '');
        if ($txnId === '') {
            throw new VartaException('INTERNAL', 'beginTransaction missing transaction_id');
        }
        return new Transaction($this, $txnId);
    }

    /**
     * @param array<string, mixed> $params
     * @return array<string, mixed>
     */
    public function txnQuery(string $txnId, string $statement, array $params = [], string $language = 'vartaql'): array
    {
        $lang = self::validateLanguage($language);
        return $this->requestJson(
            'POST',
            '/v1/transactions/' . rawurlencode($txnId) . '/query',
            [
                'vql' => $statement,
                'params' => $params === [] ? (object) [] : $params,
                'language' => $lang,
            ],
            true
        );
    }

    public function commitTransaction(string $txnId, ?string $requestId = null): int
    {
        $body = $requestId !== null && $requestId !== ''
            ? ['request_id' => $requestId]
            : (object) [];
        $resp = $this->requestJson(
            'POST',
            '/v1/transactions/' . rawurlencode($txnId) . '/commit',
            $body,
            true
        );
        return (int) ($resp['commit_seq'] ?? 0);
    }

    public function rollbackTransaction(string $txnId): void
    {
        $this->requestRaw('POST', '/v1/transactions/' . rawurlencode($txnId) . '/rollback', null, true);
    }

    public function lookupRequestId(string $requestId): ?int
    {
        $resp = $this->requestJson('GET', '/v1/idempotency/' . rawurlencode($requestId), null, true);
        return isset($resp['commit_seq']) ? (int) $resp['commit_seq'] : null;
    }

    /** @return array<string, mixed> */
    public function cdcSince(int $afterSeq = 0, int $limit = 100): array
    {
        return $this->requestJson('GET', sprintf('/v1/cdc?after_seq=%d&limit=%d', $afterSeq, $limit), null, true);
    }

    /** @return array<int, array<string, mixed>> */
    public function listDatabases(): array
    {
        $resp = $this->requestJson('GET', '/v1/databases', null, true);
        $dbs = $resp['databases'] ?? [];
        return is_array($dbs) ? $dbs : [];
    }

    /** @return array<string, mixed> */
    public function createDatabase(string $name): array
    {
        return $this->requestJson('POST', '/v1/databases', ['name' => $name], true);
    }

    public function deleteDatabase(string $name): void
    {
        $this->requestRaw('DELETE', '/v1/databases/' . rawurlencode($name), null, true);
    }

    private static function validateLanguage(string $language): string
    {
        if ($language !== 'vartaql' && $language !== 'sql') {
            throw new VartaException('INVALID_QUERY', sprintf("unsupported language '%s'", $language));
        }
        return $language;
    }

    /**
     * @param mixed $body
     * @return array<string, mixed>
     */
    private function requestJson(string $method, string $path, mixed $body, bool $auth): array
    {
        $raw = $this->requestRaw($method, $path, $body, $auth);
        if ($raw === '') {
            return [];
        }
        try {
            $decoded = json_decode($raw, true, 64, JSON_THROW_ON_ERROR);
        } catch (JsonException $e) {
            throw new VartaException('INTERNAL', 'invalid JSON response: ' . $e->getMessage(), '', 0, $e);
        }
        if (!is_array($decoded)) {
            throw new VartaException('INTERNAL', 'expected JSON object response');
        }
        return $decoded;
    }

    private function requestRaw(string $method, string $path, mixed $body, bool $auth): string
    {
        $headers = ['Accept: application/json'];
        $payload = null;
        if ($body !== null) {
            $headers[] = 'Content-Type: application/json';
            try {
                $payload = json_encode($body, JSON_THROW_ON_ERROR);
            } catch (JsonException $e) {
                throw new VartaException('INVALID_QUERY', 'failed to encode request JSON: ' . $e->getMessage(), '', 0, $e);
            }
        }
        if ($auth) {
            if ($this->token === null || $this->token === '') {
                throw new VartaException('UNAUTHENTICATED', 'client is not logged in');
            }
            $headers[] = 'Authorization: Bearer ' . $this->token;
        }
        if ($this->database !== null && $this->database !== '' && $this->database !== 'default') {
            $headers[] = 'X-Varta-Database: ' . $this->database;
        }

        $url = $this->baseUrl . $path;
        if ($this->transport !== null) {
            [$status, $respBody] = ($this->transport)($method, $url, $headers, $payload, $this->timeoutSeconds);
        } else {
            [$status, $respBody] = $this->executeCurl($method, $url, $headers, $payload);
        }

        if ($status < 200 || $status >= 300) {
            try {
                $err = json_decode($respBody, true, 64, JSON_THROW_ON_ERROR);
                if (is_array($err) && isset($err['code'])) {
                    throw new VartaException(
                        (string) $err['code'],
                        (string) ($err['message'] ?? $respBody),
                        (string) ($err['request_id'] ?? ''),
                        $status
                    );
                }
            } catch (JsonException) {
                // Fallback below when body is not JSON
            }
            throw new VartaException('INTERNAL', $respBody, '', $status);
        }

        return $respBody;
    }

    /**
     * @param array<int, string> $headers
     * @return array{int, string}
     */
    private function executeCurl(string $method, string $url, array $headers, ?string $payload): array
    {
        $ch = curl_init($url);
        if ($ch === false) {
            throw new VartaException('STORAGE_ERROR', 'failed to initialize cURL handle');
        }

        $timeoutMs = (int) max(1, round($this->timeoutSeconds * 1000.0));
        $tlsVersion = defined('CURL_SSLVERSION_TLSv1_3') ? CURL_SSLVERSION_TLSv1_3 : CURL_SSLVERSION_TLSv1_2;

        $opts = [
            CURLOPT_CUSTOMREQUEST => $method,
            CURLOPT_RETURNTRANSFER => true,
            CURLOPT_HTTPHEADER => $headers,
            CURLOPT_TIMEOUT_MS => $timeoutMs,
            CURLOPT_CONNECTTIMEOUT_MS => $timeoutMs,
            CURLOPT_SSL_VERIFYPEER => true,
            CURLOPT_SSL_VERIFYHOST => 2,
            CURLOPT_SSLVERSION => $tlsVersion,
        ];
        if ($payload !== null) {
            $opts[CURLOPT_POSTFIELDS] = $payload;
        }
        if ($this->caCertPath !== null && $this->caCertPath !== '') {
            $opts[CURLOPT_CAINFO] = $this->caCertPath;
        }

        curl_setopt_array($ch, $opts);
        $raw = curl_exec($ch);
        $errno = curl_errno($ch);
        $errMsg = curl_error($ch);
        $status = (int) curl_getinfo($ch, CURLINFO_RESPONSE_CODE);
        $ch = null;

        if ($raw === false) {
            if ($errno === CURLE_OPERATION_TIMEDOUT) {
                throw new VartaException('DEADLINE_EXCEEDED', 'request timed out: ' . $errMsg);
            }
            throw new VartaException('STORAGE_ERROR', 'transport error: ' . $errMsg);
        }

        return [$status, (string) $raw];
    }
}
