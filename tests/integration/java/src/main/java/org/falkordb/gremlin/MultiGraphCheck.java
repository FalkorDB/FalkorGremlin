package org.falkordb.gremlin;

import java.util.List;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

/** Uses several graphs of a server that is not limited to one. */
public final class MultiGraphCheck {
    public static void main(String[] args) throws Exception {
        final Cluster cluster = Cluster.build("127.0.0.1")
                .port(Integer.parseInt(System.getenv("FALKORGREMLIN_TEST_GREMLIN_PORT")))
                .credentials("default", "secret")
                .create();
        try (GraphTraversalSource unnamed = traversal().withRemote(DriverRemoteConnection.using(cluster));
             GraphTraversalSource java = traversal().withRemote(DriverRemoteConnection.using(cluster, "java"));
             GraphTraversalSource social = traversal().withRemote(DriverRemoteConnection.using(cluster, "social"))) {
            java.addV("Java").property("name", "only here").iterate();
            final List<Object> names = java.V().values("name").toList();
            if (!names.equals(List.of("only here"))) {
                throw new AssertionError("unexpected vertices in the new graph: " + names);
            }
            if (!social.V().has("name", "Alice").hasNext()) {
                throw new AssertionError("the social graph must be served by its name");
            }
            if (social.V().hasLabel("Java").hasNext() || unnamed.V().hasLabel("Java").hasNext()) {
                throw new AssertionError("graphs must be separate");
            }
        } finally {
            cluster.close();
        }
        System.out.println("Java multi-graph check passed");
    }
}
