package org.falkordb.gremlin.compat;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

import io.cucumber.plugin.event.Result;
import io.cucumber.plugin.event.Status;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import org.junit.Before;
import org.junit.Test;

public class MatrixTest {
    private static final String FEATURE = "map/ValueMap.feature";
    private static final String SCENARIO = "g_V_valueMap";

    @Before
    public void reset() {
        ScenarioState.reset();
    }

    private static Matrix.Row finished(final Status status, final Throwable error) {
        return MatrixPlugin.annotate(MatrixPlugin.classify(FEATURE, SCENARIO, new Result(status, Duration.ZERO, error)));
    }

    private static Matrix.Row mismatch(final String message) {
        return finished(Status.FAILED, new AssertionError(message));
    }

    private static List<String> differences(final Matrix.Row expected, final Matrix.Row actual) {
        return Matrix.differences(List.of(expected), List.of(actual));
    }

    @Test
    public void anIntegerMismatchThatBecomesAServerErrorFailsTheGate() {
        final Matrix.Row before = mismatch("Expected [29] but: not matched: <29L>");
        ScenarioState.recordServerError("500 FalkorDB query failed");
        final Matrix.Row after = mismatch("no result");
        assertEquals(before.status, after.status);

        final List<String> differences = differences(before, after);
        assertEquals(1, differences.size());
        for (String part : List.of("CHANGED", SCENARIO, "mismatch (result) -> mismatch (server-error)",
                "was: known: FalkorDB int64", "not matched: <29L>", "now: server error: 500 FalkorDB query failed")) {
            assertTrue(differences.get(0), differences.get(0).contains(part));
        }
    }

    @Test
    public void theTextOfAReasonIsNotCompared() {
        assertEquals(List.of(), differences(mismatch("{age=[29], name=[marko]}"), mismatch("{name=[marko], age=[29]}")));
    }

    @Test
    public void everyOutcomeHasACategory() {
        ScenarioState.requests = 1;
        assertEquals("pass (result)", finished(Status.PASSED, null).outcome());
        ScenarioState.recordServerError("500 expected");
        assertEquals("pass (server-error)", finished(Status.PASSED, null).outcome());
        reset();
        assertEquals("pass (client-error)", finished(Status.PASSED, null).outcome());
        assertEquals("skipped (upstream)", finished(Status.SKIPPED, null).outcome());
        assertEquals("error (harness)", finished(Status.FAILED, new IllegalStateException()).outcome());
        ScenarioState.recordUnexpectedStatus("599 incomplete");
        assertEquals("error (harness)", finished(Status.PASSED, null).outcome());
        reset();
        ScenarioState.recordRejection("498 unsupported");
        assertEquals("unsupported (rejected)", finished(Status.PASSED, null).outcome());
        ScenarioState.unsupportedDataset = "multi-properties";
        assertEquals("unsupported (dataset)", finished(Status.FAILED, null).outcome());
    }

    @Test
    public void regressionsAndNewScenariosAreNamed() {
        ScenarioState.requests = 1;
        final Matrix.Row pass = finished(Status.PASSED, null);
        final Matrix.Row fail = mismatch("x");
        assertTrue(differences(pass, fail).get(0).startsWith("REGRESSED"));
        assertTrue(differences(fail, pass).get(0).startsWith("CHANGED"));
        assertTrue(Matrix.differences(List.of(), List.of(pass)).get(0).startsWith("NEW"));
    }

    @Test
    public void theFileKeepsCategories() throws Exception {
        final Path file = Files.createTempFile("matrix", ".tsv");
        try {
            final List<Matrix.Row> rows = List.of(mismatch("x"));
            Matrix.write(file, rows);
            assertEquals(List.of(), Matrix.differences(rows, Matrix.read(file)));
        } finally {
            Files.delete(file);
        }
    }
}
