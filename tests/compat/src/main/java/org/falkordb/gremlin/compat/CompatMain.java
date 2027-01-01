package org.falkordb.gremlin.compat;

import java.io.FileOutputStream;
import java.io.IOException;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import org.apache.tinkerpop.gremlin.LoadGraphWith.GraphData;

/**
 * Runs upstream TinkerPop feature files against FalkorGremlin and compares each scenario's status and its
 * category with the committed capability matrix.
 *
 * <pre>
 * CompatMain --baseline FILE --results FILE --log FILE [--markdown FILE] [--update] (--all | --features LIST)
 * </pre>
 */
public final class CompatMain {
    private static final String FEATURES = "classpath:org/apache/tinkerpop/gremlin/test/features";

    private CompatMain() {
    }

    public static void main(final String[] args) throws Exception {
        Path baseline = null;
        Path results = null;
        Path log = null;
        Path markdown = null;
        Path featureList = null;
        boolean all = false;
        boolean update = false;
        for (int i = 0; i < args.length; i++) {
            switch (args[i]) {
                case "--baseline": baseline = Paths.get(args[++i]); break;
                case "--results": results = Paths.get(args[++i]); break;
                case "--log": log = Paths.get(args[++i]); break;
                case "--markdown": markdown = Paths.get(args[++i]); break;
                case "--features": featureList = Paths.get(args[++i]); break;
                case "--all": all = true; break;
                case "--update": update = true; break;
                default: throw new IllegalArgumentException("Unknown argument " + args[i]);
            }
        }
        if (baseline == null || results == null || log == null || (!all && featureList == null)) {
            throw new IllegalArgumentException("--baseline, --results, --log and --all or --features are required");
        }

        final List<String> features = new ArrayList<>();
        final Set<String> requested = new HashSet<>();
        if (all) {
            features.add(FEATURES);
        } else {
            for (String line : Files.readAllLines(featureList, StandardCharsets.UTF_8)) {
                final String feature = line.replaceAll("#.*", "").trim();
                if (!feature.isEmpty()) {
                    features.add(FEATURES + "/" + feature);
                    requested.add(feature);
                }
            }
            // Cucumber would otherwise fall back to running (and, with --update, rewriting) every feature.
            if (features.isEmpty()) throw new IllegalArgumentException(featureList + " lists no feature files");
        }
        final List<String> widths = runCucumber(features, results, log);

        final List<Matrix.Row> actual = Matrix.read(results);
        final Map<String, Integer> counts = Matrix.counts(actual);
        System.out.println("Ran " + actual.size() + " scenarios: " + counts);
        if (actual.isEmpty()) {
            System.err.println("No scenarios ran; see " + log);
            System.exit(1);
        }

        // Harness and transport failures say nothing about compatibility, so they must not become a baseline.
        if (counts.get(Matrix.ERROR) > 0) {
            System.err.println(counts.get(Matrix.ERROR) + " scenario(s) failed with a harness or transport error; see " + results);
            System.exit(1);
        }

        final Set<String> ranFeatures = new HashSet<>();
        for (Matrix.Row row : actual) ranFeatures.add(row.feature);
        // A requested feature with no results would otherwise skip both comparison and --update.
        final Set<String> empty = new HashSet<>(requested);
        empty.removeAll(ranFeatures);
        if (!empty.isEmpty()) {
            System.err.println("Requested feature(s) produced no scenarios: " + empty + "; see " + log);
            System.exit(1);
        }
        final List<Matrix.Row> expected = Matrix.read(baseline);

        final Set<String> actualKeys = new HashSet<>();
        for (Matrix.Row row : actual) actualKeys.add(row.key());
        final List<String> missing = new ArrayList<>();
        for (Matrix.Row row : Matrix.sorted(expected)) {
            if ((all || ranFeatures.contains(row.feature)) && !actualKeys.contains(row.key())) {
                missing.add(row.feature + " " + row.scenario);
            }
        }

        // The baseline cannot tell a wider integer from a wrong one.
        if (!widths.isEmpty()) {
            System.err.println(widths.size() + " traversal(s) did not return the expected 64-bit integers:");
            widths.forEach(w -> System.err.println("  " + w));
        }

        if (update) {
            if (!widths.isEmpty()) {
                System.err.println("Refusing to update the baseline");
                System.exit(1);
            }
            // An inherited Cucumber filter could otherwise silently drop baseline rows.
            if (!missing.isEmpty()) {
                System.err.println(missing.size() + " baseline scenario(s) did not run; refusing to update:");
                missing.forEach(m -> System.err.println("  " + m));
                System.err.println("Check CUCUMBER_* filters, or delete rows removed upstream from " + baseline);
                System.exit(1);
            }
            final List<Matrix.Row> merged = new ArrayList<>();
            for (Matrix.Row row : expected) if (!all && !ranFeatures.contains(row.feature)) merged.add(row);
            merged.addAll(actual);
            Matrix.write(baseline, merged);
            if (markdown != null) {
                Files.write(markdown, Matrix.markdown(merged).getBytes(StandardCharsets.UTF_8));
            }
            System.out.println("Updated " + baseline + (markdown == null ? "" : " and " + markdown));
            return;
        }

        final List<String> differences = Matrix.differences(expected, actual);
        missing.forEach(m -> differences.add("MISSING   " + m));
        if (!differences.isEmpty()) {
            System.err.println(differences.size() + " scenario(s) differ from " + baseline + ":");
            differences.forEach(d -> System.err.println("  " + d));
            System.err.println("Fix regressions, or refresh the matrix with tests/compat/run.sh --update "
                    + "if a change is intended.");
        }
        if (!differences.isEmpty() || !widths.isEmpty()) System.exit(1);
        System.out.println("All scenarios match " + baseline);
    }

    /** Returns the failures of {@link IntegerWidthCheck}, which uses the same server. */
    private static List<String> runCucumber(final List<String> features, final Path results, final Path log)
            throws IOException {
        final List<String> argv = new ArrayList<>(List.of(
                "--glue", "org.apache.tinkerpop.gremlin.features",
                "--object-factory", FalkorObjectFactory.class.getName(),
                "--plugin", MatrixPlugin.class.getName() + ":" + results.toAbsolutePath(),
                "--plugin", "summary",
                // Dry-run would report every step as passed without executing it.
                "--no-dry-run",
                "--monochrome"));
        argv.addAll(features);

        final PrintStream out = System.out;
        final PrintStream err = System.err;
        try (PrintStream logStream = new PrintStream(new FileOutputStream(log.toFile()), true,
                StandardCharsets.UTF_8.name())) {
            // Upstream step definitions print stack traces for every rejected traversal; keep them out of CI output.
            System.setOut(logStream);
            System.setErr(logStream);
            io.cucumber.core.cli.Main.run(argv.toArray(new String[0]), Thread.currentThread().getContextClassLoader());
            // The last scenario must not leave its initializer graph or a failed connection to this check.
            ScenarioState.reset();
            FalkorWorld.instance().beforeEachScenario(null);
            return IntegerWidthCheck.run(FalkorWorld.instance().getGraphTraversalSource(GraphData.MODERN));
        } finally {
            System.setOut(out);
            System.setErr(err);
            FalkorWorld.instance().close();
        }
    }
}
