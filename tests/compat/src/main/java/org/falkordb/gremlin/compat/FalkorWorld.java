package org.falkordb.gremlin.compat;

import static org.apache.tinkerpop.gremlin.process.traversal.AnonymousTraversalSource.traversal;

import io.cucumber.java.Scenario;
import org.apache.tinkerpop.gremlin.LoadGraphWith.GraphData;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.util.ser.Serializers;
import org.apache.tinkerpop.gremlin.features.World;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.structure.Graph;
import org.apache.tinkerpop.gremlin.tinkergraph.structure.TinkerFactory;
import org.apache.tinkerpop.gremlin.tinkergraph.structure.TinkerGraph;
import redis.clients.jedis.Jedis;

/**
 * Serves every upstream dataset from the single graph a FalkorGremlin module exposes. The graph is reseeded only when
 * a scenario needs a different dataset or a previous scenario may have changed it.
 */
public final class FalkorWorld implements World {
    private static final FalkorWorld INSTANCE = new FalkorWorld();
    private static final String EMPTY = "EMPTY";

    private final int gremlinPort = intEnv("FALKORGREMLIN_TEST_GREMLIN_PORT", 18182);
    private final int valkeyPort = intEnv("FALKORGREMLIN_TEST_VALKEY_PORT", 16379);
    private final String password = System.getenv().getOrDefault("FALKORGREMLIN_TEST_PASSWORD", "secret");
    private final String graph = System.getenv().getOrDefault("FALKORGREMLIN_TEST_GRAPH", "social");

    private Jedis jedis;
    private Cluster cluster;
    private String loaded;
    private boolean dirty = true;
    private TinkerGraph initializerGraph;

    private FalkorWorld() {
    }

    static FalkorWorld instance() {
        return INSTANCE;
    }

    @Override
    public void beforeEachScenario(final Scenario scenario) {
        initializerGraph = null;
        // A rejected request may close the WebSocket; start each scenario on a fresh pool after any error.
        if (cluster != null && ScenarioState.connectionTainted) {
            cluster.close();
            cluster = null;
        }
        ScenarioState.connectionTainted = false;
    }

    @Override
    public GraphTraversalSource getGraphTraversalSource(final GraphData graphData) {
        final String dataset = graphData == null ? EMPTY : graphData.name();
        if (dirty || !dataset.equals(loaded)) load(dataset);
        if (graphData == null) {
            initializerGraph = TinkerGraph.open();
            dirty = true;
        }
        return traversal().with(new RecordingRemoteConnection(DriverRemoteConnection.using(cluster(), "g"), this));
    }

    Graph initializerGraph() {
        if (initializerGraph == null) initializerGraph = TinkerGraph.open();
        return initializerGraph;
    }

    void syncInitializer() {
        if (!ScenarioState.initializerPendingSync) return;
        ScenarioState.initializerPendingSync = false;
        // Recorded explicitly because expected-error scenarios would otherwise swallow the failure as a pass.
        try {
            loader().replaceWith(initializerGraph());
        } catch (UnsupportedDatasetException e) {
            ScenarioState.unsupportedDataset = "initializer graph: " + e.getMessage();
            throw e;
        } catch (RuntimeException e) {
            ScenarioState.harnessError = "initializer copy failed: " + e;
            throw e;
        }
    }

    void markDirty() {
        dirty = true;
    }

    void close() {
        if (cluster != null) cluster.close();
        if (jedis != null) jedis.close();
    }

    private void load(final String dataset) {
        loaded = null;
        if (EMPTY.equals(dataset)) {
            loader().clear();
        } else {
            try {
                loader().replaceWith(open(dataset));
            } catch (UnsupportedDatasetException e) {
                ScenarioState.unsupportedDataset = dataset.toLowerCase() + " graph: " + e.getMessage();
                throw e;
            } catch (RuntimeException e) {
                ScenarioState.harnessError = dataset.toLowerCase() + " graph load failed: " + e;
                throw e;
            }
        }
        loaded = dataset;
        dirty = false;
    }

    private static Graph open(final String dataset) {
        switch (dataset) {
            case "MODERN":
                return TinkerFactory.createModern();
            case "CLASSIC":
                return TinkerFactory.createClassic();
            case "CREW":
                return TinkerFactory.createTheCrew();
            case "GRATEFUL":
                return TinkerFactory.createGratefulDead();
            case "SINK":
                return TinkerFactory.createKitchenSink();
            default:
                throw new IllegalArgumentException("Unknown dataset " + dataset);
        }
    }

    private GraphLoader loader() {
        if (jedis == null) {
            jedis = new Jedis("127.0.0.1", valkeyPort);
            jedis.auth(password);
        }
        return new GraphLoader(jedis, graph);
    }

    private Cluster cluster() {
        if (cluster == null) {
            cluster = Cluster.build("127.0.0.1")
                    .port(gremlinPort)
                    .credentials("default", password)
                    .serializer(Serializers.GRAPHBINARY_V1)
                    .create();
        }
        return cluster;
    }

    private static int intEnv(final String name, final int fallback) {
        final String value = System.getenv(name);
        return value == null ? fallback : Integer.parseInt(value);
    }
}
