# VartaDB PHP Connector (`sdks/php`)

TLS-1.3-first PHP 8.1+ connector for the VartaDB `/v1` HTTP JSON API (`ext-curl` + `ext-json`, zero external packages required at runtime).

## Features

- Enforces TLS verification (`CURLOPT_SSL_VERIFYPEER`, `CURLOPT_SSL_VERIFYHOST = 2`, TLS 1.3 minimum) with optional custom CA file (`$caCertPath`)
- Supports **VartaQL** (`'vartaql'`) and **SQL S1/S2** (`'sql'`) with bound parameters
- `Transaction` helper with durable idempotency `commit($requestId)` & rollback
- Multi-database scoping (`setDatabase`, `listDatabases`, `createDatabase`, `deleteDatabase`) via `X-Varta-Database`
- Idempotency (`lookupRequestId`), CDC (`cdcSince`), `/v1/capabilities`, `/v1/health`, `/v1/ready`, `/v1/metrics`
- Maps cURL operation timeouts (`CURLE_OPERATION_TIMEDOUT`) to `VartaException('DEADLINE_EXCEEDED', ...)`

## Quick Usage

```php
<?php

require 'vendor/autoload.php';

use VartaDB\VartaClient;

$client = new VartaClient('https://127.0.0.1:7443', '/path/to/server.crt', 10.0);
$client->login('admin', 'password');

$res = $client->query(
    'SELECT _id, name FROM users WHERE age >= $1',
    ['$1' => 21],
    'sql'
);
$client->logout();
```

## Run Tests

Zero-dependency standalone runner:

```sh
php sdks/php/tests/run_tests.php
```

Or via PHPUnit:

```sh
cd sdks/php && composer install && ./vendor/bin/phpunit tests
```
