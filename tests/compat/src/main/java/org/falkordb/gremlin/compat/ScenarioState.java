package org.falkordb.gremlin.compat;

/**
 * Per-scenario observations shared by the World, the recording remote connection and the matrix plugin.
 * Cucumber runs scenarios sequentially in this harness, so plain static state is sufficient.
 */
final class ScenarioState {
    static boolean inInitializer;
    static boolean initializerPendingSync;
    static String rejection;
    static String serverError;
    static String unsupportedDataset;
    static int requests;
    static String harnessError;
    static String transportError;
    static String unexpectedStatus;
    /** Survives {@link #reset()} so the World can replace a connection pool an error response may have closed. */
    static boolean connectionTainted;

    private ScenarioState() {
    }

    static void reset() {
        inInitializer = false;
        initializerPendingSync = false;
        rejection = null;
        serverError = null;
        unsupportedDataset = null;
        requests = 0;
        harnessError = null;
        transportError = null;
        unexpectedStatus = null;
    }

    static void recordRejection(final String message) {
        connectionTainted = true;
        if (rejection == null) rejection = message;
    }

    static void recordTransportError(final String message) {
        connectionTainted = true;
        if (transportError == null) transportError = message;
    }

    static void recordUnexpectedStatus(final String message) {
        connectionTainted = true;
        if (unexpectedStatus == null) unexpectedStatus = message;
    }

    static void recordServerError(final String message) {
        connectionTainted = true;
        if (serverError == null) serverError = message;
    }
}
