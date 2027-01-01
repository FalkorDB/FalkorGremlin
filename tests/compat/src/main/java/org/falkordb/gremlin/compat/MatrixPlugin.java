package org.falkordb.gremlin.compat;

import io.cucumber.plugin.ConcurrentEventListener;
import io.cucumber.plugin.event.EventPublisher;
import io.cucumber.plugin.event.PickleStepTestStep;
import io.cucumber.plugin.event.Result;
import io.cucumber.plugin.event.Status;
import io.cucumber.plugin.event.TestCase;
import io.cucumber.plugin.event.TestCaseFinished;
import io.cucumber.plugin.event.TestCaseStarted;
import io.cucumber.plugin.event.TestRunFinished;
import io.cucumber.plugin.event.TestStepFinished;
import io.cucumber.plugin.event.TestStepStarted;
import java.io.File;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/** Classifies every finished scenario and writes the per-scenario results as TSV. */
public final class MatrixPlugin implements ConcurrentEventListener {
    private static final String INITIALIZER_STEP = "the graph initializer of";
    private static final String TRAVERSAL_STEP = "the traversal of";
    private static final String FEATURE_ROOT = "org/apache/tinkerpop/gremlin/test/features/";

    private static final String INT64 = "FalkorDB int64: Integer properties returned as Long";
    /** Documented causes for accepted-but-different results; the status stays {@code mismatch}. */
    static final Map<String, String> KNOWN_MISMATCHES = Map.of(
            "map/ValueMap.feature\tg_V_valueMap", INT64,
            "map/ValueMap.feature\tg_V_valueMapXname_ageX", INT64,
            "map/ElementMap.feature\tg_V_elementMap", INT64,
            "map/ElementMap.feature\tg_V_elementMapXname_ageX", INT64,
            "filter/HasKey.feature\tg_V_both_dedup_properties_hasKeyXageX_value", INT64,
            "filter/HasKey.feature\tg_V_both_properties_dedup_hasKeyXageX_hasValueXgtX30XX_value", INT64,
            "filter/HasKey.feature\tg_V_properties_hasKeyXnull_ageX_value", INT64,
            "filter/HasValue.feature\tg_V_both_properties_dedup_hasKeyXageX_hasValueXgtX30XX_value", INT64);

    private final File output;
    private final List<Matrix.Row> rows = new ArrayList<>();

    public MatrixPlugin(final File output) {
        this.output = output;
    }

    @Override
    public void setEventPublisher(final EventPublisher publisher) {
        publisher.registerHandlerFor(TestCaseStarted.class, event -> ScenarioState.reset());
        publisher.registerHandlerFor(TestStepStarted.class, event -> {
            if (isStep(event.getTestStep(), INITIALIZER_STEP)) ScenarioState.inInitializer = true;
            // Only count requests made by the scenario's traversal, not by parameter resolution.
            if (isStep(event.getTestStep(), TRAVERSAL_STEP)) ScenarioState.requests = 0;
        });
        publisher.registerHandlerFor(TestStepFinished.class, event -> {
            if (isStep(event.getTestStep(), INITIALIZER_STEP)) ScenarioState.inInitializer = false;
        });
        publisher.registerHandlerFor(TestCaseFinished.class, this::finished);
        publisher.registerHandlerFor(TestRunFinished.class, event -> {
            try {
                Matrix.write(output.toPath(), rows);
            } catch (IOException e) {
                throw new UncheckedIOException(e);
            }
        });
    }

    private static boolean isStep(final Object step, final String text) {
        return step instanceof PickleStepTestStep && text.equals(((PickleStepTestStep) step).getStep().getText());
    }

    private void finished(final TestCaseFinished event) {
        final TestCase testCase = event.getTestCase();
        final String uri = testCase.getUri().toString();
        final int root = uri.indexOf(FEATURE_ROOT);
        final String feature = root < 0 ? uri : uri.substring(root + FEATURE_ROOT.length());
        rows.add(annotate(classify(feature, testCase.getName(), event.getResult())));
    }

    static Matrix.Row annotate(final Matrix.Row row) {
        final String known = KNOWN_MISMATCHES.get(row.key());
        // Only result-assertion mismatches carry the documented cause; server errors keep their own reason.
        if (known == null || !Matrix.MISMATCH.equals(row.status) || !Matrix.RESULT.equals(row.category)) return row;
        return new Matrix.Row(row.feature, row.scenario, row.status, row.category, "known: " + known + "; ", row.reason);
    }

    static Matrix.Row classify(final String feature, final String scenario, final Result result) {
        final Throwable error = result.getError();
        if (ScenarioState.harnessError != null) {
            return new Matrix.Row(feature, scenario, Matrix.ERROR, Matrix.HARNESS, "harness: " + ScenarioState.harnessError);
        }
        if (ScenarioState.unsupportedDataset != null) {
            return new Matrix.Row(feature, scenario, Matrix.UNSUPPORTED, Matrix.DATASET, "dataset: " + ScenarioState.unsupportedDataset);
        }
        final UnsupportedDatasetException dataset = find(error, UnsupportedDatasetException.class);
        if (dataset != null) {
            return new Matrix.Row(feature, scenario, Matrix.UNSUPPORTED, Matrix.DATASET, "dataset: " + dataset.getMessage());
        }
        // A 498 rejection is never a pass, even when the scenario expects the traversal to fail.
        if (ScenarioState.rejection != null) {
            return new Matrix.Row(feature, scenario, Matrix.UNSUPPORTED, Matrix.REJECTED, "rejected: " + ScenarioState.rejection);
        }
        final Status status = result.getStatus();
        // Expected-error scenarios accept any exception, so a transport failure must not count as a pass.
        if (ScenarioState.unexpectedStatus != null) {
            return new Matrix.Row(feature, scenario, Matrix.ERROR, Matrix.HARNESS, "unexpected status: " + ScenarioState.unexpectedStatus);
        }
        if (ScenarioState.transportError != null) {
            return new Matrix.Row(feature, scenario, Matrix.ERROR, Matrix.HARNESS, "transport: " + ScenarioState.transportError);
        }
        if (status == Status.PASSED) {
            final String category;
            final String reason;
            if (ScenarioState.requests == 0) {
                category = Matrix.CLIENT_ERROR;
                reason = "client-side: the expected error is raised before any request reaches FalkorGremlin";
            } else if (ScenarioState.serverError != null) {
                category = Matrix.SERVER_ERROR;
                reason = "expected error raised by FalkorGremlin: " + ScenarioState.serverError;
            } else {
                category = Matrix.RESULT;
                reason = "";
            }
            return new Matrix.Row(feature, scenario, Matrix.PASS, category, reason);
        }
        if (status == Status.SKIPPED) {
            return new Matrix.Row(feature, scenario, Matrix.SKIPPED, Matrix.UPSTREAM, "upstream: " + message(error));
        }
        if (status == Status.FAILED) {
            if (ScenarioState.serverError != null) {
                return new Matrix.Row(feature, scenario, Matrix.MISMATCH, Matrix.SERVER_ERROR, "server error: " + ScenarioState.serverError);
            }
            final AssertionError assertion = find(error, AssertionError.class);
            if (assertion != null) {
                return new Matrix.Row(feature, scenario, Matrix.MISMATCH, Matrix.RESULT, "result: " + message(assertion));
            }
        }
        return new Matrix.Row(feature, scenario, Matrix.ERROR, Matrix.HARNESS, status + ": " + message(error));
    }

    private static <T extends Throwable> T find(final Throwable error, final Class<T> type) {
        for (Throwable cause = error; cause != null; cause = cause.getCause()) {
            if (type.isInstance(cause)) return type.cast(cause);
            if (cause.getCause() == cause) break;
        }
        return null;
    }

    private static String message(final Throwable error) {
        if (error == null) return "";
        final String message = error.getMessage();
        return error.getClass().getSimpleName() + (message == null ? "" : " " + message);
    }
}
