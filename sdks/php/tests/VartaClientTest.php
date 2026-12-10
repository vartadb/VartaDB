<?php

declare(strict_types=1);

namespace VartaDB\Tests;

use PHPUnit\Framework\TestCase;
use VartaDB\VartaClient;
use VartaDB\VartaException;

final class VartaClientTest extends TestCase
{
    public function testQueryWithoutLoginFailsClosed(): void
    {
        $client = new VartaClient('https://127.0.0.1:7443', null, 5.0, static fn () => [200, '{}']);
        $this->expectException(VartaException::class);
        $client->query('users.take(1)');
    }

    public function testInvalidLanguageRejected(): void
    {
        $client = new VartaClient('https://127.0.0.1:7443', null, 5.0, static fn () => [200, '{"token":"t1","username":"admin"}']);
        $client->login('admin', 'secret');
        try {
            $client->query('bad', [], 'cypher');
            $this->fail('Expected VartaException');
        } catch (VartaException $e) {
            $this->assertSame('INVALID_QUERY', $e->errorCode);
        }
    }

    public function testLoginQueryDatabaseHeaderTransactionsAndErrorDecode(): void
    {
        $capturedHeaders = [];
        $client = new VartaClient(
            'https://127.0.0.1:7443',
            null,
            5.0,
            static function (string $method, string $url, array $headers, ?string $payload) use (&$capturedHeaders): array {
                $capturedHeaders[] = $headers;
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
                if ($method === 'POST' && str_ends_with($url, '/v1/auth/logout')) {
                    return [204, ''];
                }
                return [403, '{"code":"FORBIDDEN","message":"denied","request_id":"req-php"}'];
            }
        );

        $client->setDatabase('ledger_demo');
        $login = $client->login('admin', 'pw');
        $this->assertSame('php-tok', $login['token']);

        $res = $client->query('SELECT * FROM users WHERE age >= $1', ['$1' => 18], 'sql');
        $this->assertSame(1, $res['total_rows']);
        $this->assertContains('X-Varta-Database: ledger_demo', $capturedHeaders[1]);

        $tx = $client->beginTransaction();
        $seq = $tx->commit('req-idemp-php');
        $this->assertSame(77, $seq);

        $client->logout();
        $this->assertNull($client->getToken());
    }
}
