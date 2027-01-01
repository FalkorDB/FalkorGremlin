package org.falkordb.gremlin.compat;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

/** Per-scenario capability matrix: TSV persistence and Markdown rendering. */
final class Matrix {
    static final String PASS = "pass";
    static final String UNSUPPORTED = "unsupported";
    static final String MISMATCH = "mismatch";
    static final String SKIPPED = "skipped";
    static final String ERROR = "error";
    static final List<String> STATUSES = List.of(PASS, UNSUPPORTED, MISMATCH, SKIPPED, ERROR);

    /** What decided the status. Unlike the reason, these are compared with the baseline. */
    static final String RESULT = "result";
    static final String SERVER_ERROR = "server-error";
    static final String CLIENT_ERROR = "client-error";
    static final String REJECTED = "rejected";
    static final String DATASET = "dataset";
    static final String UPSTREAM = "upstream";
    static final String HARNESS = "harness";

    private static final String HEADER = "feature\tscenario\tstatus\tcategory\treason";
    private static final int MAX_REASON = 200;

    static final class Row {
        final String feature;
        final String scenario;
        final String status;
        final String category;
        final String reason;

        Row(final String feature, final String scenario, final String status, final String category,
            final String reason) {
            this(feature, scenario, status, category, "", reason);
        }

        /** The prefix is kept outside the reason's length budget so annotations do not hide diagnostics. */
        Row(final String feature, final String scenario, final String status, final String category,
            final String prefix, final String reason) {
            this.feature = feature;
            this.scenario = scenario;
            this.status = status;
            this.category = category;
            this.reason = prefix + clean(reason);
        }

        String key() {
            return feature + '\t' + scenario;
        }

        /** What the gate compares. */
        String outcome() {
            return status + " (" + category + ")";
        }
    }

    private Matrix() {
    }

    static List<Row> read(final Path path) throws IOException {
        final List<Row> rows = new ArrayList<>();
        if (!Files.exists(path)) return rows;
        for (String line : Files.readAllLines(path, StandardCharsets.UTF_8)) {
            if (line.isEmpty() || line.equals(HEADER)) continue;
            final String[] cells = line.split("\t", 5);
            if (cells.length != 5) throw new IOException("Malformed matrix row in " + path + ": " + line);
            rows.add(new Row(cells[0], cells[1], cells[2], cells[3], cells[4]));
        }
        return rows;
    }

    static void write(final Path path, final List<Row> rows) throws IOException {
        final List<String> lines = new ArrayList<>();
        lines.add(HEADER);
        for (Row row : sorted(rows)) {
            lines.add(row.feature + '\t' + row.scenario + '\t' + row.status + '\t' + row.category + '\t'
                    + row.reason);
        }
        if (path.getParent() != null) Files.createDirectories(path.getParent());
        Files.write(path, lines, StandardCharsets.UTF_8);
    }

    static List<Row> sorted(final List<Row> rows) {
        final List<Row> copy = new ArrayList<>(rows);
        copy.sort(Comparator.comparing((Row r) -> r.feature).thenComparing(r -> r.scenario));
        return copy;
    }

    /**
     * Describes every scenario whose status or category is not the expected one. Reasons may differ, because they
     * contain incidental text such as the iteration order of maps.
     */
    static List<String> differences(final List<Row> expected, final List<Row> actual) {
        final Map<String, Row> byKey = new HashMap<>();
        for (Row row : expected) byKey.put(row.key(), row);
        final List<String> differences = new ArrayList<>();
        for (Row row : sorted(actual)) {
            final Row base = byKey.get(row.key());
            final String name = row.feature + " " + row.scenario + ": ";
            if (base == null) {
                differences.add("NEW       " + name + row.outcome() + detail("now", row));
            } else if (!base.outcome().equals(row.outcome())) {
                final boolean regressed = PASS.equals(base.status) && !PASS.equals(row.status);
                differences.add((regressed ? "REGRESSED " : "CHANGED   ") + name + base.outcome() + " -> "
                        + row.outcome() + detail("was", base) + detail("now", row));
            }
        }
        return differences;
    }

    private static String detail(final String when, final Row row) {
        return row.reason.isEmpty() ? "" : "\n      " + when + ": " + row.reason;
    }

    static Map<String, Integer> counts(final List<Row> rows) {
        final Map<String, Integer> counts = new LinkedHashMap<>();
        for (String status : STATUSES) counts.put(status, 0);
        for (Row row : rows) counts.merge(row.status, 1, Integer::sum);
        return counts;
    }

    static String markdown(final List<Row> rows) {
        final Map<String, List<Row>> byFeature = new TreeMap<>();
        for (Row row : sorted(rows)) byFeature.computeIfAbsent(row.feature, k -> new ArrayList<>()).add(row);
        final StringBuilder md = new StringBuilder();
        md.append("# TinkerPop 3.8 compatibility matrix\n\n")
                .append("<!-- Generated by tests/compat/run.sh --update. Do not edit by hand. -->\n\n")
                .append("Results of running the upstream Apache TinkerPop 3.8.3 Gherkin feature suite ")
                .append("(`gremlin-test`) against FalkorGremlin over sessionless bytecode, WebSocket and ")
                .append("GraphBinary v1. The per-scenario source of truth is ")
                .append("[`tests/compat/capability-matrix.tsv`](../tests/compat/capability-matrix.tsv).\n\n")
                .append("| Status | Meaning |\n| --- | --- |\n")
                .append("| `pass` | The upstream assertions succeed. For expected-error scenarios the reason ")
                .append("notes whether the error came from the Java client or from FalkorGremlin. |\n")
                .append("| `unsupported` | FalkorGremlin rejects the traversal (status 498), or the scenario's graph ")
                .append("cannot be represented in FalkorDB (multi/meta-properties, unsupported value types). ")
                .append("Expected-error scenarios that are rejected are counted here, not as passes. |\n")
                .append("| `mismatch` | FalkorGremlin accepts the traversal but returns a different result, or fails ")
                .append("at runtime (status 500) where a result is expected. These are semantic gaps; a reason ")
                .append("prefixed `known:` records a documented cause. |\n")
                .append("| `skipped` | Upstream marks the scenario as not runnable from Gherkin. |\n")
                .append("| `error` | Harness failure, or a transport failure with no server response. |\n\n")
                .append("The gate also compares what decided each status, so a `mismatch` in the `result` that becomes ")
                .append("a `server-error` fails the run:\n\n")
                .append("| Category | Meaning |\n| --- | --- |\n")
                .append("| `result` | The upstream assertions decided: they succeeded, or the result is different. |\n")
                .append("| `server-error` | FalkorGremlin accepted the traversal and failed at runtime. |\n")
                .append("| `client-error` | The Java client raised the expected error without a request. |\n")
                .append("| `rejected` | FalkorGremlin rejected the traversal. |\n")
                .append("| `dataset` | FalkorDB cannot represent the scenario's graph. |\n")
                .append("| `upstream` | Upstream does not run the scenario. |\n")
                .append("| `harness` | The harness or the connection failed. |\n\n")
                .append("## Protocol baseline\n\n| Capability | Status in this run |\n| --- | --- |\n")
                .append("| Bytecode requests (`traversal` processor, alias `g`) | Supported |\n")
                .append("| WebSocket, sessionless, SASL PLAIN authentication | Supported |\n")
                .append("| GraphBinary v1 | Supported for the value types listed in the README; other types are ")
                .append("rejected with status 498 |\n")
                .append("| GraphSON, scripts, sessions, transactions | Unsupported (not exercised by the suite) |\n")
                .append("| Traversal source `with()` options (`OptionsStrategy`) | Supported for the options listed in ")
                .append("the README; other options are rejected with status 498 |\n")
                .append("| Other traversal strategies and source instructions | Unsupported (rejected with status 498) |\n")
                .append("| Writes | `allow-writes true` and `allow-drop-all true`; only the README's write subset |\n\n")
                .append("Datasets are copied from TinkerGraph into the single FalkorDB graph the module serves. ")
                .append("Empty-graph initializers run on a local TinkerGraph and are copied the same way, so ")
                .append("only the scenario's traversal is sent to FalkorGremlin. FalkorDB assigns its own element ")
                .append("IDs and stores integers as 64-bit values.\n\n");

        final Map<String, Integer> total = counts(rows);
        md.append("## Summary\n\n| Scenarios |");
        for (String status : STATUSES) md.append(' ').append(status).append(" |");
        md.append("\n| ---: |");
        for (int i = 0; i < STATUSES.size(); i++) md.append(" ---: |");
        md.append("\n| ").append(rows.size()).append(" |");
        for (String status : STATUSES) md.append(' ').append(total.get(status)).append(" |");
        md.append("\n\n| Status | Category | Scenarios |\n| --- | --- | ---: |\n");
        final Map<String, Integer> categories = new TreeMap<>();
        for (Row row : rows) categories.merge("`" + row.status + "` | `" + row.category + "`", 1, Integer::sum);
        categories.forEach((name, count) -> md.append("| ").append(name).append(" | ").append(count).append(" |\n"));
        md.append("\n## By feature\n\n| Feature | Scenarios |");
        for (String status : STATUSES) md.append(' ').append(status).append(" |");
        md.append("\n| --- | ---: |");
        for (int i = 0; i < STATUSES.size(); i++) md.append(" ---: |");
        md.append('\n');
        for (Map.Entry<String, List<Row>> entry : byFeature.entrySet()) {
            final Map<String, Integer> counts = counts(entry.getValue());
            md.append("| `").append(entry.getKey()).append("` | ").append(entry.getValue().size()).append(" |");
            for (String status : STATUSES) md.append(' ').append(counts.get(status)).append(" |");
            md.append('\n');
        }

        reasons(md, rows);
        section(md, rows, PASS, "Passing scenarios", true);
        section(md, rows, MISMATCH, "Semantic mismatches", true);
        section(md, rows, ERROR, "Harness errors", true);
        return md.toString();
    }

    private static void reasons(final StringBuilder md, final List<Row> rows) {
        final Map<String, Integer> counts = new LinkedHashMap<>();
        for (Row row : rows) {
            if (row.status.equals(UNSUPPORTED)) counts.merge(row.reason, 1, Integer::sum);
        }
        final List<Map.Entry<String, Integer>> sorted = new ArrayList<>(counts.entrySet());
        sorted.sort(Map.Entry.<String, Integer>comparingByValue().reversed().thenComparing(Map.Entry.comparingByKey()));
        md.append("\n## Top unsupported reasons\n\n| Scenarios | Reason |\n| ---: | --- |\n");
        for (Map.Entry<String, Integer> entry : sorted.subList(0, Math.min(40, sorted.size()))) {
            md.append("| ").append(entry.getValue()).append(" | ").append(escape(entry.getKey())).append(" |\n");
        }
    }

    private static String escape(final String text) {
        return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("|", "\\|");
    }

    private static void section(final StringBuilder md, final List<Row> rows, final String status,
                                final String title, final boolean withReason) {
        final List<Row> selected = new ArrayList<>();
        for (Row row : sorted(rows)) if (row.status.equals(status)) selected.add(row);
        md.append("\n## ").append(title).append(" (").append(selected.size()).append(")\n\n");
        if (selected.isEmpty()) {
            md.append("None.\n");
            return;
        }
        md.append("<details>\n<summary>Show ").append(selected.size()).append(" scenarios</summary>\n\n");
        md.append(withReason ? "| Feature | Scenario | Category | Reason |\n| --- | --- | --- | --- |\n"
                : "| Feature | Scenario | Category |\n| --- | --- | --- |\n");
        for (Row row : selected) {
            md.append("| `").append(row.feature).append("` | `").append(row.scenario).append("` | `")
                    .append(row.category).append("` |");
            if (withReason) md.append(' ').append(escape(row.reason)).append(" |");
            md.append('\n');
        }
        md.append("\n</details>\n");
    }

    private static String clean(final String reason) {
        if (reason == null) return "";
        String text = reason.replaceAll("\\s+", " ").trim();
        if (text.length() > MAX_REASON) text = text.substring(0, MAX_REASON - 3) + "...";
        return text;
    }
}
