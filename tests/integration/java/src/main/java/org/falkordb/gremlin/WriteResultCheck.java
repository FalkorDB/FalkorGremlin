package org.falkordb.gremlin;

import java.util.concurrent.CompletionException;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.exception.ResponseException;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.P;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.util.message.ResponseStatusCode;
import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

/** Expects RESULTSET_SIZE 2 and writes to be enabled. */
public final class WriteResultCheck {
    private static final String LABEL = "WriteResultJava";

    public static void main(String[] args) throws Exception {
        final Cluster cluster = Cluster.build("127.0.0.1")
                .port(Integer.parseInt(System.getenv().getOrDefault("FALKORGREMLIN_TEST_GREMLIN_PORT", "18182")))
                .credentials("default", "secret")
                .create();
        try (GraphTraversalSource g = traversal().withRemote(DriverRemoteConnection.using(cluster))) {
            try {
                for (int n = 0; n < 4; n++) g.addV(LABEL).property("n", n).iterate();

                equal(2, g.V().hasLabel(LABEL).has("n", P.lt(2)).property("fits", true).toList().size());

                ResponseException failure = null;
                try {
                    g.V().hasLabel(LABEL).property("active", true).toList();
                } catch (CompletionException | IllegalStateException error) {
                    for (Throwable cause = error; cause != null && failure == null; cause = cause.getCause()) {
                        if (cause instanceof ResponseException) failure = (ResponseException) cause;
                    }
                    if (failure == null) throw error;
                }
                if (failure == null) throw new AssertionError("an incomplete result must be reported");
                equal(ResponseStatusCode.SERVER_ERROR_SERIALIZATION, failure.getResponseStatusCode());
                equal(4L, g.V().hasLabel(LABEL).has("active", true).count().next());

                g.V().hasLabel(LABEL).property("quiet", true).iterate();
                equal(4L, g.V().hasLabel(LABEL).has("quiet", true).count().next());
            } finally {
                g.V().hasLabel(LABEL).drop().iterate();
            }
        } finally {
            cluster.close();
        }
        System.out.println("Java tells complete write results from incomplete ones");
    }

    private static void equal(Object expected, Object actual) {
        if (!expected.equals(actual)) throw new AssertionError("Expected " + expected + ", got " + actual);
    }
}
