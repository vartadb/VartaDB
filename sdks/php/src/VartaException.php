<?php

declare(strict_types=1);

namespace VartaDB;

use RuntimeException;
use Throwable;

/**
 * Structured exception thrown by {@see VartaClient} and {@see Transaction}.
 */
final class VartaException extends RuntimeException
{
    public readonly string $errorCode;
    public readonly string $requestId;
    public readonly int $httpStatus;

    public function __construct(
        string $errorCode,
        string $message,
        string $requestId = '',
        int $httpStatus = 0,
        ?Throwable $previous = null
    ) {
        $formatted = $requestId !== ''
            ? sprintf('VartaError(%s): %s (req=%s)', $errorCode, $message, $requestId)
            : sprintf('VartaError(%s): %s', $errorCode, $message);
        parent::__construct($formatted, $httpStatus, $previous);
        $this->errorCode = $errorCode;
        $this->requestId = $requestId;
        $this->httpStatus = $httpStatus;
    }
}
