package org.falkordb.gremlin.compat;

import static org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.__.outE;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.function.Supplier;
import org.apache.tinkerpop.gremlin.process.traversal.Order;
import org.apache.tinkerpop.gremlin.process.traversal.Path;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversal;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.structure.T;

/**
 * FalkorDB stores integers with 64 bits, so upstream scenarios that expect an {@code Integer} are a {@code mismatch}.
 * These traversals have the shapes of those scenarios and check that nothing but the width is different. Java's
 * {@code equals} compares the type as well: {@code 29} is not equal to {@code 29L}.
 */
final class IntegerWidthCheck {
    private final List<String> failures = new ArrayList<>();

    private IntegerWidthCheck() {
    }

    /** Expects the "modern" graph. Returns one line for each failure. */
    static List<String> run(final GraphTraversalSource g) {
        final IntegerWidthCheck check = new IntegerWidthCheck();
        check.equal("values", List.of(27L, 29L, 32L, 35L), () -> g.V().<Object>values("age").order().toList());
        check.equal("constant", List.of(123L), () -> marko(g).constant(123).toList());
        check.equal("union of constants", List.of(1L, 2L),
                () -> marko(g).union(constant(1), constant(2)).order().toList());
        check.equal("min", 27L, () -> g.V().values("age").min().next());
        check.equal("max", 35L, () -> g.V().values("age").max().next());
        check.equal("sum", 123L, () -> g.V().values("age").sum().next());
        check.equal("property value", List.of(29L), () -> marko(g).properties("age").value().toList());
        check.equal("valueMap", Map.of("name", List.of("marko"), "age", List.of(29L)),
                () -> marko(g).valueMap("name", "age").next());
        check.equal("elementMap", Map.of("id", "Long", "label", "person", "name", "marko", "age", 29L), () -> {
            // FalkorDB assigns the ID.
            final Map<Object, Object> map = new HashMap<>(marko(g).elementMap("name", "age").next());
            map.put("id", map.remove(T.id).getClass().getSimpleName());
            map.put("label", map.remove(T.label));
            return map;
        });
        check.equal("project", Map.of("a", 3L, "b", 29L),
                () -> marko(g).project("a", "b").by(outE().count()).by("age").next());
        check.equal("select", Map.of("a", 29L, "n", "marko"),
                () -> marko(g).as("a", "n").select("a", "n").by("age").by("name").next());
        check.equal("path", List.of(List.of(29L, 27L), List.of(29L, 32L)), () -> {
            final List<Object> paths = new ArrayList<>();
            for (Path path : marko(g).out("knows").order().by("age", Order.asc).path().by("age").toList()) {
                paths.add(path.objects());
            }
            return paths;
        });
        check.equal("group", Map.of("marko", List.of(29L), "vadas", List.of(27L), "josh", List.of(32L),
                "peter", List.of(35L)), () -> g.V().hasLabel("person").group().by("name").by("age").next());
        check.equal("groupCount", Map.of(27L, 1L, 29L, 1L, 32L, 1L, 35L, 1L),
                () -> g.V().hasLabel("person").groupCount().by("age").next());
        return check.failures;
    }

    private static GraphTraversal<?, ?> marko(final GraphTraversalSource g) {
        return g.V().has("person", "name", "marko");
    }

    @SuppressWarnings({"unchecked", "rawtypes"})
    private static GraphTraversal constant(final Object value) {
        return org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.__.constant(value);
    }

    private void equal(final String name, final Object expected, final Supplier<Object> traversal) {
        try {
            final Object actual = traversal.get();
            if (!Objects.equals(expected, actual)) {
                failures.add(name + ": expected " + typed(expected) + ", got " + typed(actual));
            }
        } catch (RuntimeException error) {
            failures.add(name + ": " + error);
        }
    }

    /** Shows the type of every number. */
    private static String typed(final Object value) {
        if (value instanceof Number) return value + " (" + value.getClass().getSimpleName() + ")";
        if (value instanceof List) {
            final List<String> items = new ArrayList<>();
            for (Object item : (List<?>) value) items.add(typed(item));
            return items.toString();
        }
        if (value instanceof Map) {
            final List<String> entries = new ArrayList<>();
            ((Map<?, ?>) value).forEach((key, item) -> entries.add(typed(key) + "=" + typed(item)));
            return entries.toString();
        }
        return String.valueOf(value);
    }
}
