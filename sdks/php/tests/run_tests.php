<?php

declare(strict_types=1);

require_once __DIR__ . '/../src/VartaException.php';
require_once __DIR__ . '/../src/Transaction.php';
require_once __DIR__ . '/../src/VartaClient.php';

use VartaDB\VartaClient;
use VartaDB\VartaException;

function assertTrue(bool $cond, string $msg): void
{
    if (!$cond) {
        throw new RuntimeException("Assertion failed: {$msg}");
    }
}

// 1. Negative: query without login must fail closed locally.
$unauthClient = new VartaClient('https://127.0.0.1:7443', null, 5.0, static fn (): array => [200, '{}']);
$caughtUnauth = false;
try {
    $unauthClient->query('users.take(1)');
} catch (VartaException $e) {
    $caughtUnauth = ($e->errorCode === 'UNAUTHENTICATED');
}
assertTrue($caughtUnauth, 'expected UNAUTHENTICATED before login');

// 2. Positive + Negative: login, SQL query, X-Varta-Database header, invalid language, txn, idempotency, CDC, logout, error decode.
$captured = [];
$client = new VartaClient(
    'https://127.0.0.1:7443',
    null,
    5.0,
    static function (string $method, string $url, array $headers, ?string $payload) use (&$captured): array {
        $captured[] = [$method, $url, $headers, $payload];
        if ($method === 'GET' && str_ends_with($url, '/v1/health')) {
            return [200, '{"status":"ok","version":"0.1.0"}'];
        }
        if ($method === 'POST' && str_ends_with($url, '/v1/auth/login')) {
            return [200, '{"token":"php-tok","username":"admin"}'];
        }
        if ($method === 'POST' && str_ends_with($url, '/v1/query')) {
            return [200, '{"kind":"rows","rows":[{"_id":"u1"}],"total_rows":1}'];
        }
        if ($method === 'POST' && str_ends_with($url, '/v1/transactions')) {
            return [200, '{"transaction_id":"tx-php-1"}'];
        }
        if ($method === 'POST' && str_ends_with($url, '/v1/transactions/tx-php-1/commit')) {
            return [200, '{"commit_seq":77}'];
        }
        if ($method === 'GET' && str_ends_with($url, '/v1/idempotency/req-idemp-php')) {
            return [200, '{"request_id":"req-idemp-php","commit_seq":77}'];
        }
        if ($method === 'GET' && str_ends_with($url, '/v1/databases')) {
            return [200, '{"databases":[{"name":"default","is_default":true,"ready":true}]}'];
        }
        if ($method === 'GET' && str_contains($url, '/v1/cdc?')) {
            return [200, '{"events":[],"latest_seq":77}'];
        }
        if ($method === 'POST' && str_ends_with($url, '/v1/auth/logout')) {
            return [204, ''];
        }
        return [403, '{"code":"FORBIDDEN","message":"denied","request_id":"req-php-err"}'];
    }
);

$health = $client->health();
assertTrue(($health['status'] ?? '') === 'ok', 'health ok');

$client->setDatabase('ledger_demo');
$login = $client->login('admin', 'pw');
assertTrue(($login['token'] ?? '') === 'php-tok', 'login token');

$res = $client->query('SELECT * FROM users WHERE age >= $1', ['$1' => 18], 'sql');
assertTrue(($res['total_rows'] ?? 0) === 1, 'sql query rows');
assertTrue(in_array('X-Varta-Database: ledger_demo', $captured[2][2], true), 'X-Varta-Database header sent');

$caughtLang = false;
try {
    $client->query('bad', [], 'cypher');
} catch (VartaException $e) {
    $caughtLang = ($e->errorCode === 'INVALID_QUERY');
}
assertTrue($caughtLang, 'invalid language rejected');

$tx = $client->beginTransaction();
assertTrue($tx->transactionId === 'tx-php-1', 'txn id');
$seq = $tx->commit('req-idemp-php');
assertTrue($seq === 77, 'commit seq 77');
assertTrue($client->lookupRequestId('req-idemp-php') === 77, 'idempotency lookup');

$dbs = $client->listDatabases();
assertTrue(count($dbs) === 1 && ($dbs[0]['name'] ?? '') === 'default', 'listDatabases');

$cdc = $client->cdcSince(0, 25);
assertTrue(($cdc['latest_seq'] ?? 0) === 77, 'cdcSince');

$caughtForbidden = false;
try {
    $client->createDatabase('bad_db');
} catch (VartaException $e) {
    $caughtForbidden = ($e->errorCode === 'FORBIDDEN' && $e->requestId === 'req-php-err');
}
assertTrue($caughtForbidden, 'server error decoded');

$client->logout();
assertTrue($client->getToken() === null, 'token cleared on logout');

fwrite(STDOUT, "VartaDB PHP SDK tests: ALL PASS\n");
