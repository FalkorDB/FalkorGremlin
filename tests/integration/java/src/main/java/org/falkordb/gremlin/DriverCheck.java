package org.falkordb.gremlin;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.function.Function;
import org.apache.commons.configuration2.BaseConfiguration;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.exception.ResponseException;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.Order;
import org.apache.tinkerpop.gremlin.process.traversal.P;
import org.apache.tinkerpop.gremlin.process.traversal.TextP;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversal;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.process.traversal.strategy.optimization.LazyBarrierStrategy;
import org.apache.tinkerpop.gremlin.structure.Edge;
import org.apache.tinkerpop.gremlin.structure.Graph;
import org.apache.tinkerpop.gremlin.structure.T;
import org.apache.tinkerpop.gremlin.structure.Vertex;
import org.apache.tinkerpop.gremlin.tinkergraph.structure.TinkerGraph;
import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

public final class DriverCheck {
    private static GraphTraversalSource expected;
    private static GraphTraversalSource actual;

    public static void main(String[] args) throws Exception {
        final Cluster cluster = Cluster.build("127.0.0.1")
                .port(Integer.parseInt(System.getenv().getOrDefault("FALKORGREMLIN_TEST_GREMLIN_PORT", "18182")))
                .credentials("default", "secret")
                .create();
        Graph graph = null;
        try (GraphTraversalSource remote = traversal().withRemote(DriverRemoteConnection.using(cluster))) {
            actual = remote;
            graph = fixture(remote);
            expected = graph.traversal();
            checkExistingSubset();
            checkEdgeStartsAndUndirectedSteps();
            checkPredicates();
            checkProjections();
            checkOrderAndRange();
        } finally {
            cluster.close();
            if (graph != null) {
                graph.close();
            }
        }

        System.out.println("Java Gremlin 3.8.1 differential checks passed");
    }

    private static void checkExistingSubset() {
        same("vertex count", g -> g.V().count());
        same("out values", g -> g.V().hasLabel("Person").out("KNOWS").values("name"));
        same("parallel edge destinations", g -> g.V().has("name", "Alice").outE("KNOWS").inV().values("name"));
        same("edge source references", g -> g.V().has("name", "Alice").outE("KNOWS").outV().values("name"));
        same("incoming edge sources", g -> g.V().has("name", "Bob").inE("KNOWS").outV().values("name"));
        same("incoming edge labels", g -> g.V().has("name", "Bob").inE().label());
        same("revisiting parallel edges", g -> g.V().has("name", "Alice").out("KNOWS").in("KNOWS").values("name"));
        same("scalar equality", g -> g.V().has("age", 37).values("name"));
        same("deduplicated values", g -> g.V().hasLabel("Person").out("KNOWS").values("name").dedup());
        same("missing properties", g -> g.V().values("missing"));
        same("empty result count", g -> g.V().hasLabel("Nobody").count());
        same("limit before count", g -> g.V().limit(2).count());
        same("zero limit", g -> g.V().limit(0).count());
        same("terminal limit", g -> g.V().has("name", "Carol").values("name").limit(1));
        equal("float widens exactly", 1L, actual.V().has("widened", 0.1f).count().next());
        final Object alice = id("Alice");
        same("duplicate IDs", g -> g.V(alice, alice).count());
        same("deduplicated IDs", g -> g.V(alice, alice).dedup().count());
        final Object bob = id("Bob");
        same("V(id).out parallel edges", g -> g.V(alice).out().values("name"));
        same("V(id).in", g -> g.V(bob).in().values("name"));
        same("V(id).outE", g -> g.V(alice).outE().label());
        same("V(id).inE", g -> g.V(bob).inE("KNOWS").outV().values("name"));
        same("V(id, id).out duplicates", g -> g.V(alice, alice).out("KNOWS").values("name"));
        same("V(ids).in duplicates", g -> g.V(bob, alice, bob).in().values("name"));
        same("V(ids).outE duplicates", g -> g.V(alice, bob, alice).outE().id());
        same("V(id).inE count", g -> g.V(bob, bob).inE().count());
        same("V(id).out.in", g -> g.V(alice).out("KNOWS").in("KNOWS").values("name"));

        if (!(actual.V().next().id() instanceof Number)) {
            throw new AssertionError("FalkorDB vertex ids should be numeric");
        }
        final Edge edge = actual.V().has("name", "Alice").outE("KNOWS").next();
        if (!"KNOWS".equals(edge.label())) {
            throw new AssertionError("Expected a native KNOWS edge, got " + edge);
        }

        try {
            actual.V().drop().iterate();
            throw new AssertionError("Unsupported mutation unexpectedly succeeded");
        } catch (RuntimeException expectedFailure) {
            equal("read-only vertex count", 3L, actual.V().count().next());
        }
    }

    private static void checkEdgeStartsAndUndirectedSteps() {
        final Object likes = actual.V().has("name", "Alice").outE("LIKES").id().next();
        same("edge count", g -> g.E().count());
        same("edge labels", g -> g.E().label());
        same("edge ids", g -> g.E().id());
        same("edge endpoints", g -> g.E().outV().values("name"));
        same("edge in endpoints", g -> g.E().inV().values("name"));
        same("edge by id with duplicates", g -> g.E(likes, likes).inV().values("name"));
        same("missing edge id", g -> g.E(987654321L).count());
        same("edge property filter", g -> g.E().has("weight", 0.5).label());
        same("both", g -> g.V().both().values("name"));
        same("both with label", g -> g.V().both("KNOWS").values("name"));
        same("self-loop both", g -> g.V().has("name", "Carol").both("LIKES").values("name"));
        same("self-loop bothE", g -> g.V().has("name", "Carol").bothE().label());
        same("self-loop bothE count", g -> g.V().has("name", "Carol").bothE("LIKES").count());
        same("bothE otherV", g -> g.V().bothE().otherV().values("name"));
        same("bothE inV", g -> g.V().bothE().inV().values("name"));
        same("bothE outV", g -> g.V().bothE().outV().values("name"));
        same("bothE then traversal", g -> g.V().has("name", "Bob").bothE("KNOWS").otherV().out("LIKES").values("name"));
        same("outE otherV", g -> g.V().has("name", "Alice").outE().otherV().values("name"));
        same("inE otherV", g -> g.V().has("name", "Carol").inE().otherV().values("name"));
        same("deduplicated bothE", g -> g.V().bothE().dedup().count());
        same("bothE edge references", g -> g.V().has("name", "Carol").bothE().id());
    }

    private static void checkPredicates() {
        final Object alice = id("Alice");
        final Object bob = id("Bob");
        final Object likes = actual.V().has("name", "Alice").outE("LIKES").id().next();
        same("hasId", g -> g.V().hasId(alice).values("name"));
        same("hasId varargs", g -> g.V().hasId(alice, bob).values("name"));
        same("hasId within", g -> g.V().hasId(P.within(alice, bob)).values("name"));
        same("hasId without", g -> g.V().hasId(P.without(alice)).values("name"));
        same("hasId neq", g -> g.V().hasId(P.neq(alice)).values("name"));
        same("hasId missing", g -> g.V().hasId(987654321L).count());
        same("edge hasId", g -> g.E().hasId(P.eq(likes)).label());
        same("traversed edge hasId", g -> g.V().outE().hasId(likes).inV().values("name"));
        same("eq", g -> g.V().has("name", P.eq("Bob")).values("name"));
        same("neq skips missing", g -> g.V().has("age", P.neq(1)).values("name"));
        same("neq across types", g -> g.V().has("name", P.neq(1)).values("name"));
        same("eq across numeric types", g -> g.V().has("age", P.eq(37.0)).values("name"));
        same("within", g -> g.V().has("name", P.within("Alice", "Carol", "Nobody")).values("name"));
        same("within collection", g -> g.V().has("name", P.within(Arrays.asList("Bob"))).values("name"));
        same("within mixed types", g -> g.V().has("age", P.within(37, "37")).values("name"));
        same("empty within", g -> g.V().has("name", P.within()).count());
        same("without", g -> g.V().has("name", P.without("Alice")).values("name"));
        same("without skips missing", g -> g.V().has("age", P.without(1)).values("name"));
        same("empty without", g -> g.V().has("name", P.without()).count());
        same("empty without skips missing", g -> g.V().has("age", P.without()).values("name"));
        same("empty within on missing", g -> g.V().has("age", P.within()).count());
        same("startingWith", g -> g.V().has("name", TextP.startingWith("A")).values("name"));
        same("endingWith", g -> g.V().has("name", TextP.endingWith("ol")).values("name"));
        same("containing", g -> g.V().has("name", TextP.containing("o")).values("name"));
        same("empty containing", g -> g.V().has("name", TextP.containing("")).count());
        same("case-sensitive text", g -> g.V().has("name", TextP.startingWith("a")).count());
        // TinkerGraph throws ClassCastException here; FalkorGremlin filters non-string values out.
        equal("text on non-string", 0L, actual.V().has("age", TextP.containing("3")).count().next());
        same("text on missing", g -> g.V().has("missing", TextP.startingWith("")).count());
    }

    private static void checkProjections() {
        same("multi-key values", g -> g.V().values("name", "age"));
        same("repeated and missing keys", g -> g.V().values("name", "name", "missing"));
        same("typed values", g -> g.V().has("name", "Alice").values("score", "samples", "active"));
        same("edge values", g -> g.E().values("weight", "since"));
        same("multi-key value count", g -> g.V().values("name", "age").count());
        same("multi-key value dedup", g -> g.V().out().values("name", "age").dedup());
        same("valueMap", g -> g.V().valueMap());
        same("valueMap keys", g -> g.V().valueMap("name", "missing", "name"));
        same("valueMap typed", g -> g.V().has("name", "Alice").valueMap("score", "samples"));
        same("edge valueMap", g -> g.E().valueMap());
        same("elementMap", g -> g.V().elementMap());
        same("elementMap keys", g -> g.V().elementMap("age"));
        same("edge elementMap", g -> g.E().elementMap());
        same("undirected edge elementMap", g -> g.V().bothE().elementMap());
        same("traversed edge elementMap keys", g -> g.V().has("name", "Alice").outE("LIKES").elementMap("since"));
        same("deduplicated valueMap", g -> g.V().out("KNOWS").valueMap("name").dedup());
        same("elementMap count", g -> g.V().bothE().elementMap().count());
        same("limited elementMap", g -> g.V().has("name", "Bob").elementMap().limit(1));
    }

    private static void checkOrderAndRange() {
        final Object alice = id("Alice");
        final Object bob = id("Bob");
        final Object carol = id("Carol");
        sameSequence("order by key", g -> g.V().order().by("name").values("name"));
        sameSequence("order by key descending", g -> g.V().order().by("name", Order.desc).values("name"));
        sameSequence("order elements by default", g -> g.V(carol, alice, bob).order().id());
        sameSequence("order elements descending", g -> g.V().order().by(Order.desc).id());
        sameSequence("order by id", g -> g.V().order().by(T.id, Order.desc).values("name"));
        sameSequence("order edges by label and id", g -> g.E().order().by(T.label, Order.desc).by(T.id).id());
        sameSequence("order drops missing keys", g -> g.V().order().by("age").values("name"));
        sameSequence("order drops missing secondary keys", g -> g.V().order().by("name").by("age").count());
        sameSequence("order edges by property", g -> g.E().order().by("weight", Order.desc).inV().values("name"));
        sameSequence("order ties", g -> g.V().order().by(T.label).by("name", Order.desc).values("name"));
        sameSequence("order ties break by id", g -> g.V().order().by(T.label).values("name"));
        sameSequence("stable consecutive orders", g -> g.V().order().by("name", Order.desc).order().by(T.label).values("name"));
        sameSequence("stable order across inV", g -> g.E().order().by(T.label).inV().order().by(T.label).id());
        sameSequence("stable order across inV window", g -> g.E().order().by(T.id, Order.desc).inV().order().by(T.label).range(1, 4).id());
        sameSequence("dedup then consecutive orders", g -> g.V().dedup().order().by("name", Order.desc).order().by(T.label));
        sameSequence("order duplicate traversers", g -> g.V().both().order().by("name").values("name"));
        sameSequence("order duplicate traversers window", g -> g.V().both().order().by("name").range(2, 7).values("name"));
        sameSequence("order values", g -> g.V().out().values("name").order());
        sameSequence("order values descending", g -> g.V().values("name").order().by(Order.desc));
        sameSequence("order mixed value types", g -> g.V().values("name", "age", "active", "score").order());
        sameSequence("order mixed value types descending", g -> g.V().values("name", "age", "active", "score").order().by(Order.desc));
        sameSequence("order labels", g -> g.E().label().order());
        sameSequence("reorder after projection", g -> g.V().order().by("name").values("name").order().by(Order.desc));
        sameSequence("order then filter", g -> g.V().order().by("name").has("name", P.neq("Bob")).values("name"));
        sameSequence("order then sparse values", g -> g.V().order().by("name", Order.desc).values("age", "score").limit(1));
        sameSequence("order then elementMap", g -> g.V().order().by("name", Order.desc).elementMap("name"));
        sameSequence("edge order then elementMap", g -> g.V().outE().order().by(T.id, Order.desc).elementMap());
        sameSequence("undirected edge order then outV", g -> g.V().bothE().order().by(T.id).outV().values("name"));
        sameSequence("order then dedup", g -> g.V().both().order().by("name").dedup().limit(3));
        sameSequence("dedup then order", g -> g.V().out().values("name").dedup().order().by(Order.desc));
        sameSequence("dedup vertices then order", g -> g.V().both().dedup().order().by("name", Order.desc).limit(2));
        sameSequence("dedup edges then order", g -> g.V().bothE().dedup().order().by(T.id, Order.desc).skip(1));
        sameSequence("order count", g -> g.V().order().by("age").count());
        sameSequence("order ids with duplicates", g -> g.V(bob, alice, bob).order().by("name").values("name"));

        for (int low = 0; low <= 4; low++) {
            final int from = low;
            sameSequence("skip " + low, g -> g.V().order().by("name").skip(from).values("name"));
            sameSequence("open range " + low, g -> g.V().order().by("name").range(from, -1).values("name"));
            for (int high = low; high <= 4; high++) {
                final int to = high;
                sameSequence("range " + low + "," + high, g -> g.V().order().by("name").range(from, to).values("name"));
                sameSequence("value range " + low + "," + high, g -> g.V().values("name").order().range(from, to));
                sameSequence("range count " + low + "," + high, g -> g.V().range(from, to).count());
            }
        }
        sameSequence("range after sparse projection", g -> g.V().order().by("name").values("age").range(0, 1));
        sameSequence("range before sparse projection", g -> g.V().order().by("name").range(0, 1).values("age"));
        sameSequence("range before filter", g -> g.V().order().by("name").limit(2).has("name", P.neq("Alice")).values("name"));
        sameSequence("consecutive ranges", g -> g.V().both().order().by("name").range(1, 9).range(2, 5).values("name"));
        sameSequence("limit then skip", g -> g.V().order().by("name").limit(2).skip(1).values("name"));
        sameSequence("order after range", g -> g.V().order().by("name").limit(2).order().by("name", Order.desc).values("name"));
        sameSequence("range then dedup", g -> g.V().both().order().by("name").limit(4).values("name").dedup());
        sameSequence("edge range then inV", g -> g.V().outE().order().by(T.id).range(1, 4).inV().values("name"));
        rejected("shuffle", g -> g.V().order().by(Order.shuffle));
        rejected("traversal after order", g -> g.V().order().by("name").out());
    }

    /**
     * Like {@link #same}, but the result order must match too. LazyBarrierStrategy is disabled for the reference
     * because its bulking groups equal traversers and so reorders results after order().
     */
    private static void sameSequence(String name, Function<GraphTraversalSource, GraphTraversal<?, ?>> traversal) {
        final List<String> expectedValues = new ArrayList<>();
        traversal.apply(expected.withoutStrategies(LazyBarrierStrategy.class)).forEachRemaining(value -> expectedValues.add(canonical(value)));
        final List<String> actualValues = new ArrayList<>();
        traversal.apply(actual).forEachRemaining(value -> actualValues.add(canonical(value)));
        if (!expectedValues.equals(actualValues)) {
            throw new AssertionError(name + " differs: expected " + expectedValues + ", got " + actualValues);
        }
    }

    private static void rejected(String name, Function<GraphTraversalSource, GraphTraversal<?, ?>> traversal) {
        try {
            traversal.apply(actual).toList();
        } catch (RuntimeException failure) {
            for (Throwable cause = failure; cause != null; cause = cause.getCause()) {
                if (cause instanceof ResponseException
                        && ((ResponseException) cause).getResponseStatusCode().getValue() == 498) {
                    return;
                }
            }
            throw failure;
        }
        throw new AssertionError(name + " should be rejected");
    }

    private static Object id(String name) {
        return actual.V().has("name", name).id().next();
    }

    private static Graph fixture(GraphTraversalSource remote) {
        final BaseConfiguration configuration = new BaseConfiguration();
        configuration.setProperty("gremlin.tinkergraph.vertexIdManager", "LONG");
        configuration.setProperty("gremlin.tinkergraph.edgeIdManager", "LONG");
        final Graph graph = TinkerGraph.open(configuration);
        // Mirror FalkorDB's ids so id(), hasId(), and elementMap() compare exactly.
        graph.addVertex(T.id, id("Alice"), T.label, "Person", "name", "Alice", "active", true,
                "score", 1.0000000000000002, "samples", Arrays.asList(1, 1.0000000000000002),
                "wide", 9.223372036854776e18, "widened", 0.10000000149011612);
        graph.addVertex(T.id, id("Bob"), T.label, "Person", "name", "Bob", "age", 37);
        graph.addVertex(T.id, id("Carol"), T.label, "Person", "name", "Carol");
        for (Edge edge : remote.E().toList()) {
            final Vertex out = graph.vertices(edge.outVertex().id()).next();
            final Vertex in = graph.vertices(edge.inVertex().id()).next();
            if ("LIKES".equals(edge.label()) && !out.equals(in)) {
                out.addEdge(edge.label(), in, T.id, edge.id(), "weight", 0.5, "since", 2020);
            } else {
                out.addEdge(edge.label(), in, T.id, edge.id());
            }
        }
        if (!graph.traversal().E().count().next().equals(6L)) {
            throw new AssertionError("Unexpected FalkorDB edge fixture");
        }
        return graph;
    }

    private static void same(String name, Function<GraphTraversalSource, GraphTraversal<?, ?>> traversal) {
        final List<String> expectedValues = canonicalize(traversal.apply(expected).toList());
        final List<String> actualValues = canonicalize(traversal.apply(actual).toList());
        if (!expectedValues.equals(actualValues)) {
            throw new AssertionError(name + " differs: expected " + expectedValues + ", got " + actualValues);
        }
    }

    private static List<String> canonicalize(List<?> values) {
        final List<String> result = new ArrayList<>();
        for (Object value : values) {
            result.add(canonical(value));
        }
        Collections.sort(result);
        return result;
    }

    // Maps are compared by entries regardless of iteration order; numbers by value.
    private static String canonical(Object value) {
        if (value instanceof Map) {
            final List<String> entries = new ArrayList<>();
            for (Map.Entry<?, ?> entry : ((Map<?, ?>) value).entrySet()) {
                entries.add(canonical(entry.getKey()) + "=" + canonical(entry.getValue()));
            }
            Collections.sort(entries);
            return "{" + String.join(", ", entries) + "}";
        }
        if (value instanceof List) {
            final List<String> items = new ArrayList<>();
            for (Object item : (List<?>) value) {
                items.add(canonical(item));
            }
            return "[" + String.join(", ", items) + "]";
        }
        // Scalars carry a type tag so a string "1" never matches the integer 1.
        // Integer/Long are intentionally normalized, as are Float/Double.
        if (value instanceof Byte || value instanceof Short || value instanceof Integer || value instanceof Long) {
            return "int:" + ((Number) value).longValue();
        }
        if (value instanceof Float || value instanceof Double) {
            return "double:" + ((Number) value).doubleValue();
        }
        if (value instanceof String) {
            return "string:" + value;
        }
        if (value instanceof Boolean) {
            return "boolean:" + value;
        }
        if (value == null) {
            return "null";
        }
        if (value instanceof Edge) {
            final Edge edge = (Edge) value;
            return "e[" + canonical(edge.id()) + "][" + canonical(edge.outVertex().id()) + "-" + edge.label() + "->" + canonical(edge.inVertex().id()) + "]";
        }
        if (value instanceof Vertex) {
            return "v[" + canonical(((Vertex) value).id()) + "]";
        }
        return value.getClass().getName() + ":" + value;
    }

    private static void equal(String name, Object expected, Object actual) {
        if (!expected.equals(actual)) {
            throw new AssertionError(name + " differs: expected " + expected + ", got " + actual);
        }
    }
}
