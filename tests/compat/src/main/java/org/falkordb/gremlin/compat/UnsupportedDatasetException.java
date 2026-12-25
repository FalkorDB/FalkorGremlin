package org.falkordb.gremlin.compat;

/** Raised when a scenario's graph data cannot be represented in FalkorDB by design. */
final class UnsupportedDatasetException extends RuntimeException {
    UnsupportedDatasetException(final String message) {
        super(message);
    }
}
