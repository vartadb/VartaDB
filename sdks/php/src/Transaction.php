<?php

declare(strict_types=1);

namespace VartaDB;

/**
 * Represents an active server-side transaction bound to a {@see VartaClient} session.
 */
final class Transaction
{
    private bool $closed = false;

    public function __construct(
        private readonly VartaClient $client,
        public readonly string $transactionId
    ) {
    }

    /**
     * Executes a single VartaQL or SQL statement within this transaction.
     *
     * @param array<string, mixed> $params
     * @return array<string, mixed>
     */
    public function query(string $statement, array $params = [], string $language = 'vartaql'): array
    {
        return $this->client->txnQuery($this->transactionId, $statement, $params, $language);
    }

    /**
     * Commits the transaction durably, optionally supplying a durable idempotency request ID.
     */
    public function commit(?string $requestId = null): int
    {
        $seq = $this->client->commitTransaction($this->transactionId, $requestId);
        $this->closed = true;
        return $seq;
    }

    /**
     * Rolls back the transaction if it has not already completed.
     */
    public function rollback(): void
    {
        if (!$this->closed) {
            $this->client->rollbackTransaction($this->transactionId);
            $this->closed = true;
        }
    }

    public function __destruct()
    {
        if (!$this->closed && $this->client->getToken() !== null) {
            try {
                $this->rollback();
            } catch (\Throwable) {
                // Avoid throwing from PHP destructor
            }
        }
    }
}
