package org.falkordb.gremlin;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.structure.Edge;
import org.apache.tinkerpop.gremlin.structure.Graph;
import org.apache.tinkerpop.gremlin.structure.T;
import org.apache.tinkerpop.gremlin.tinkergraph.structure.TinkerGraph;
import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

public final class DriverCheck {
    public static void main(String[] args) throws Exception {
        final Graph graph = fixture();
        final Cluster cluster = Cluster.build("127.0.0.1")
                .port(Integer.parseInt(System.getenv().getOrDefault("FALKORGREMLIN_TEST_GREMLIN_PORT", "18182")))
                .credentials("default", "secret")
                .create();

        try (GraphTraversalSource expected = graph.traversal();
             GraphTraversalSource actual =
                     traversal().withRemote(DriverRemoteConnection.using(cluster))) {
            equal("vertex count", expected.V().count().next(), actual.V().count().next());
            compare("out values",
                    expected.V().hasLabel("Person").out("KNOWS").values("name").toList(),
                    actual.V().hasLabel("Person").out("KNOWS").values("name").toList());
            compare("parallel edge destinations",
                    expected.V().has("name", "Alice").outE("KNOWS").inV().values("name").toList(),
                    actual.V().has("name", "Alice").outE("KNOWS").inV().values("name").toList());
            compare("edge source references",
                    expected.V().has("name", "Alice").outE("KNOWS").outV().values("name").toList(),
                    actual.V().has("name", "Alice").outE("KNOWS").outV().values("name").toList());
            compare("incoming edge sources",
                    expected.V().has("name", "Bob").inE("KNOWS").outV().values("name").toList(),
                    actual.V().has("name", "Bob").inE("KNOWS").outV().values("name").toList());
            compare("incoming edge labels",
                    expected.V().has("name", "Bob").inE().label().toList(),
                    actual.V().has("name", "Bob").inE().label().toList());
            compare("revisiting parallel edges",
                    expected.V().has("name", "Alice").out("KNOWS").in("KNOWS").values("name").toList(),
                    actual.V().has("name", "Alice").out("KNOWS").in("KNOWS").values("name").toList());
            compare("scalar equality",
                    expected.V().has("age", 37).values("name").toList(),
                    actual.V().has("age", 37).values("name").toList());
            compare("deduplicated values",
                    expected.V().hasLabel("Person").out("KNOWS").values("name").dedup().toList(),
                    actual.V().hasLabel("Person").out("KNOWS").values("name").dedup().toList());
            compare("missing properties",
                    expected.V().values("missing").toList(),
                    actual.V().values("missing").toList());
            equal("empty result count",
                    expected.V().hasLabel("Nobody").count().next(),
                    actual.V().hasLabel("Nobody").count().next());
            equal("limit before count", expected.V().limit(2).count().next(), actual.V().limit(2).count().next());
            equal("zero limit", expected.V().limit(0).count().next(), actual.V().limit(0).count().next());
            compare("terminal limit",
                    expected.V().has("name", "Carol").values("name").limit(1).toList(),
                    actual.V().has("name", "Carol").values("name").limit(1).toList());
            equal("float widens exactly", 1L, actual.V().has("widened", 0.1f).count().next());
            final Object alice = actual.V().has("name", "Alice").id().next();
            final Object expectedAlice = expected.V().has("name", "Alice").id().next();
            equal("duplicate IDs", expected.V(expectedAlice, expectedAlice).count().next(),
                    actual.V(alice, alice).count().next());
            equal("deduplicated IDs", expected.V(expectedAlice, expectedAlice).dedup().count().next(),
                    actual.V(alice, alice).dedup().count().next());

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
        } finally {
            cluster.close();
            graph.close();
        }

        System.out.println("Java Gremlin 3.8.1 differential checks passed");
    }

    private static Graph fixture() {
        final Graph graph = TinkerGraph.open();
        final org.apache.tinkerpop.gremlin.structure.Vertex alice =
                graph.addVertex(T.label, "Person", "name", "Alice");
        final org.apache.tinkerpop.gremlin.structure.Vertex bob =
                graph.addVertex(T.label, "Person", "name", "Bob", "age", 37);
        final org.apache.tinkerpop.gremlin.structure.Vertex carol =
                graph.addVertex(T.label, "Person", "name", "Carol");

        alice.addEdge("KNOWS", bob);
        alice.addEdge("KNOWS", bob);
        bob.addEdge("KNOWS", alice);
        bob.addEdge("KNOWS", carol);
        return graph;
    }

    private static void compare(String name, List<?> expected, List<?> actual) {
        final List<String> expectedValues = canonicalize(expected);
        final List<String> actualValues = canonicalize(actual);
        if (!expectedValues.equals(actualValues)) {
            throw new AssertionError(name + " differs: expected " + expectedValues + ", got " + actualValues);
        }
    }

    private static List<String> canonicalize(List<?> values) {
        final List<String> result = new ArrayList<>();
        for (Object value : values) {
            result.add(String.valueOf(value));
        }
        Collections.sort(result);
        return result;
    }

    private static void equal(String name, Object expected, Object actual) {
        if (!expected.equals(actual)) {
            throw new AssertionError(name + " differs: expected " + expected + ", got " + actual);
        }
    }
}
