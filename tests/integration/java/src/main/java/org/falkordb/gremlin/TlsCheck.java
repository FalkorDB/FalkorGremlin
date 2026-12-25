package org.falkordb.gremlin;

import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

/** Connects over TLS with the trust store given as the argument. */
public final class TlsCheck {
    public static void main(String[] args) throws Exception {
        final Cluster cluster = Cluster.build("localhost")
                .port(Integer.parseInt(System.getenv("FALKORGREMLIN_TEST_TLS_PORT")))
                .enableSsl(true)
                .trustStore(args[0])
                .trustStorePassword("changeit")
                .credentials("default", "secret")
                .create();
        try (GraphTraversalSource g = traversal().withRemote(DriverRemoteConnection.using(cluster))) {
            g.addV("RemoteJava").iterate();
            final long count = g.V().hasLabel("RemoteJava").count().next();
            if (count != 1) {
                throw new AssertionError("expected 1 vertex over TLS, got " + count);
            }
        } finally {
            cluster.close();
        }
        System.out.println("Java TLS check passed");
    }
}
