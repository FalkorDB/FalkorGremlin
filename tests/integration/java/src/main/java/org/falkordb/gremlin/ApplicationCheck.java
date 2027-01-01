package org.falkordb.gremlin;

import java.util.List;
import java.util.Map;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.Order;
import org.apache.tinkerpop.gremlin.process.traversal.P;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.__;
import org.apache.tinkerpop.gremlin.structure.Vertex;
import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

public final class ApplicationCheck {
    public static void main(String[] args) throws Exception {
        final Cluster cluster = Cluster.build("127.0.0.1")
                .port(Integer.parseInt(System.getenv().getOrDefault("FALKORGREMLIN_TEST_GREMLIN_PORT", "18182")))
                .credentials("default", "secret")
                .create();
        try (GraphTraversalSource g = traversal().withRemote(DriverRemoteConnection.using(cluster))) {
            equal("adult neighbors", List.of("Bob"), g.V().has("Person", "name", "Alice")
                    .out("KNOWS").has("age", P.gte(18)).values("name").dedup().toList());

            equal("connections by type", Map.of("KNOWS", 2L, "LIKES", 1L), g.V().has("Person", "name", "Alice")
                    .outE().group().by(__.label()).by(__.count()).next());

            equal("two-hop neighbors", List.of("Alice", "Carol"), g.V().has("Person", "name", "Alice")
                    .repeat(__.out("KNOWS")).times(2).values("name").dedup().order().toList());

            equal("first page", List.of("Alice", "Bob"), g.V().hasLabel("Person")
                    .order().by("name").range(0, 2).values("name").toList());
            equal("second page", List.of("Carol"), g.V().hasLabel("Person")
                    .order().by("name").range(2, 4).values("name").toList());
            equal("last person", List.of("Carol"), g.V().hasLabel("Person")
                    .order().by("name", Order.desc).limit(1).values("name").toList());
            equal("batched people", List.of("Alice", "Bob", "Carol"), g.with("batchSize", 1).V().hasLabel("Person")
                    .values("name").order().toList());

            equal("pending invitations before write", List.of(), g.V().hasLabel("Invitation").toList());
            final Vertex invitation = g.addV("Invitation").property("recipient", "Carol").next();
            try {
                equal("created label", "Invitation", invitation.label());
                equal("persisted recipient", List.of("Carol"), g.V(invitation.id())
                        .hasLabel("Invitation").values("recipient").toList());
            } finally {
                g.V(invitation.id()).drop().iterate();
            }
            equal("pending invitations after cleanup", List.of(), g.V().hasLabel("Invitation").toList());
        } finally {
            cluster.close();
        }
        System.out.println("Java application traversal smoke checks passed");
    }

    private static void equal(String scenario, Object expected, Object actual) {
        if (!expected.equals(actual)) {
            throw new AssertionError(scenario + " expected " + expected + ", got " + actual);
        }
    }
}
