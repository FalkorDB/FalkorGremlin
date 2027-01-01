package org.falkordb.gremlin;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.TreeSet;
import java.util.function.Function;
import org.apache.commons.configuration2.BaseConfiguration;
import org.apache.tinkerpop.gremlin.driver.Cluster;
import org.apache.tinkerpop.gremlin.driver.exception.ResponseException;
import org.apache.tinkerpop.gremlin.driver.remote.DriverRemoteConnection;
import org.apache.tinkerpop.gremlin.process.traversal.Order;
import org.apache.tinkerpop.gremlin.process.traversal.P;
import org.apache.tinkerpop.gremlin.process.traversal.Scope;
import org.apache.tinkerpop.gremlin.process.traversal.Path;
import org.apache.tinkerpop.gremlin.process.traversal.TextP;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversal;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.__;
import org.apache.tinkerpop.gremlin.process.traversal.strategy.verification.ReadOnlyStrategy;
import org.apache.tinkerpop.gremlin.process.traversal.strategy.optimization.LazyBarrierStrategy;
import org.apache.tinkerpop.gremlin.structure.Column;
import org.apache.tinkerpop.gremlin.structure.Edge;
import org.apache.tinkerpop.gremlin.structure.Graph;
import org.apache.tinkerpop.gremlin.structure.Property;
import org.apache.tinkerpop.gremlin.structure.T;
import org.apache.tinkerpop.gremlin.structure.Vertex;
import org.apache.tinkerpop.gremlin.structure.VertexProperty;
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
            checkFilterSteps();
            checkElementForms();
            checkReductions();
            checkProject();
            checkGroups();
            checkCollections();
            checkCoalesce();
            checkProperties();
            checkTail();
            checkRepeat();
            checkEmitAndUntil();
            checkMatch();
            checkLocal();
            checkRequestOptions();
            checkProjections();
            checkOrderAndRange();
            checkPathsAndBranches();
            checkConcurrentFirstRequests();
        } finally {
            cluster.close();
            if (graph != null) {
                graph.close();
            }
        }

        System.out.println("Java Gremlin 3.8.3 differential checks passed");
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

    private static void checkRequestOptions() {
        final GraphTraversalSource options = actual.with("evaluationTimeout", 4000L).with("userAgent", "test")
                .with("materializeProperties", "tokens");
        for (int size : new int[] {1, 2, 3, 100}) {
            equal("batchSize " + size, canonicalize(expected.V().both().values("name").toList()),
                    canonicalize(options.with("batchSize", size).V().both().values("name").toList()));
        }
        rejected("zero batchSize", g -> g.with("batchSize", 0).V());
        rejected("negative evaluationTimeout", g -> g.with("evaluationTimeout", -1L).V());
        rejected("materializeProperties all", g -> g.with("materializeProperties", "all").V());
        rejected("unknown option", g -> g.with("unknown", 1).V());
        rejected("other strategy", g -> g.withStrategies(ReadOnlyStrategy.instance()).V());
        GraphTraversal<Vertex, Vertex> slow = actual.with("evaluationTimeout", 50L).V();
        for (int hop = 0; hop < 16; hop++) {
            slow = slow.both();
        }
        final long start = System.nanoTime();
        try {
            slow.count().next();
        } catch (RuntimeException failure) {
            if (System.nanoTime() - start > 3_000_000_000L) {
                throw new AssertionError("evaluationTimeout had no effect", failure);
            }
            for (Throwable cause = failure; cause != null; cause = cause.getCause()) {
                if (cause instanceof ResponseException
                        && ((ResponseException) cause).getResponseStatusCode().getValue() == 500
                        && cause.getMessage().toLowerCase().contains("time")) {
                    return;
                }
            }
            throw failure;
        }
        throw new AssertionError("a slow traversal must time out");
    }

    private static void checkProject() {
        same("project elements", g -> g.V().project("a", "b"));
        same("project no vertices", g -> g.V().hasLabel("Nobody").project("a", "n", "all", "first").by()
                .by(__.out().count()).by(__.out().fold()).by(__.out()));
        same("project no edges", g -> g.E().hasLabel("NONE").project("a", "n", "all").by(T.id)
                .by(__.inV().count()).by(__.outV().fold()));
        same("project no page", g -> g.V().order().limit(0).project("n").by(__.out().count()));
        same("project nothing and fold", g -> g.V().hasLabel("Nobody").project("n").by(__.out().fold()).fold());
        same("project edges", g -> g.E().project("edge", "id", "label", "since").by().by(T.id).by(T.label).by("since"));
        same("project missing keys", g -> g.V().project("name", "age").by("name").by("age"));
        same("project reuses by()", g -> g.V().project("a", "b", "c").by("name").by(T.label));
        same("project lists", g -> g.V().project("samples").by("samples"));
        same("project counts", g -> g.V().project("name", "out", "in").by("name").by(__.out().count()).by(__.in().count()));
        same("project count of values", g -> g.V().project("n").by(__.values("age").count()));
        same("project first value", g -> g.V().project("n").by(__.out("LIKES").values("name")));
        same("project first element", g -> g.V().project("n", "e").by(__.out("LIKES")).by(__.outE("LIKES")));
        same("project filters", g -> g.V().project("n").by(__.has("age", P.gt(30)).values("name")));
        same("project fold", g -> g.V().project("n").by(__.out("LIKES").values("name").fold()));
        same("project fold elements", g -> g.V().project("n", "e").by(__.out("LIKES").fold()).by(__.outE("LIKES").fold()));
        same("project fold of lists", g -> g.V().project("n").by(__.values("samples").fold()));
        same("project from edges", g -> g.E().project("from", "to").by(__.outV().values("name")).by(__.inV().values("name")));
        same("project union", g -> g.V().project("n").by(__.union(__.out(), __.in()).count()));
        same("project repeated traversers", g -> g.V().out().project("name", "n").by("name").by(__.both().count()));
        same("project count", g -> g.V().project("n").by(__.out().count()).count());
        same("project fold rows", g -> g.V().order().by("name").project("n").by("name").fold());
        sameSequence("project keeps the order", g -> g.V().order().by("name", Order.desc)
                .project("name", "n").by("name").by(__.out().count()));
        sameSequence("project keeps the order of a page", g -> g.V().order().by("name").skip(1).limit(2)
                .project("name", "n").by("name").by(__.out().count()));
        sameSequence("limit after project", g -> g.V().order().by("name").project("n").by(__.out().count()).limit(2));
        final Map<String, java.util.function.Supplier<GraphTraversal<Object, ?>>> maps = Map.of(
                "valueMap", () -> __.start().valueMap(), "valueMap keys", () -> __.start().valueMap("name", "since", "none"),
                "elementMap", () -> __.start().elementMap(), "elementMap keys", () -> __.start().elementMap("samples", "weight"));
        maps.forEach((name, map) -> {
            same("project " + name, g -> g.V().project("n", "map").by("name").by(map.get()));
            same("project edge " + name, g -> g.E().project("map").by(map.get()));
        });
        same("project valueMap of others", g -> g.V().project("out", "edges").by(__.out().valueMap().fold())
                .by(__.outE().valueMap().fold()));
        same("project elementMap of others", g -> g.V().project("out", "edges").by(__.out().elementMap().fold())
                .by(__.outE("LIKES").elementMap("weight").fold()));
        // The order of both directions is unspecified.
        same("project elementMap of both directions", g -> g.V().project("edges").by(__.bothE("LIKES").elementMap("weight").fold())
                .unfold().select(Column.values).unfold());
        same("project first elementMap", g -> g.V().project("likes", "edge").by(__.out("LIKES").elementMap())
                .by(__.outE("LIKES").elementMap()));
        same("project ends of edges", g -> g.E().project("edge", "from", "to").by(__.elementMap())
                .by(__.outV().elementMap("name")).by(__.inV().valueMap("name")));
        same("project no maps", g -> g.V().project("map", "all").by(__.out("NONE").valueMap()).by(__.out("NONE").elementMap().fold()));
        same("project empty maps", g -> g.V().project("map", "all").by(__.valueMap("none")).by(__.valueMap("none").fold()));
        same("project map count", g -> g.V().project("n").by(__.out().valueMap().count()));
        same("project maps folded", g -> g.V().project("map").by(__.elementMap()).fold());
        same("project maps unfold", g -> g.V().project("n", "map").by("name").by(__.valueMap()).unfold());
        same("project maps values", g -> g.V().project("n", "map").by("name").by(__.valueMap()).select(Column.values));
        same("project maps each value", g -> g.V().project("n", "map").by("name").by(__.valueMap()).select(Column.values).unfold());
        same("project maps size", g -> g.V().project("n", "map").by("name").by(__.valueMap()).count(Scope.local));
        same("project list of maps size", g -> g.V().project("all").by(__.out().valueMap().fold()).select(Column.values).count(Scope.local));
        sameSequence("project maps in order", g -> g.V().order().by("name").project("map").by(__.valueMap("name")));
        same("group maps", g -> g.V().group().by(T.label).by(__.valueMap("name").fold()));
        same("group maps of others", g -> g.V().group().by("name").by(__.outE().elementMap().fold()));
        rejected("project maps twice unfold", g -> g.V().project("map").by(__.valueMap()).select(Column.values).unfold().unfold());
        rejected("project maps local", g -> g.V().project("map").by(__.valueMap()).select(Column.values).unfold().count(Scope.local));
        same("project maps keys dedup", g -> g.V().project("n", "map").by("name").by(__.valueMap()).select(Column.keys).unfold().dedup());
        same("project map count dedup", g -> g.V().project("n").by(__.out().valueMap().count()).dedup());
        same("groupCount by map count", g -> g.V().groupCount().by(__.out().elementMap().count()));
        rejected("project maps dedup", g -> g.V().project("map").by(__.valueMap()).dedup());
        rejected("group by map", g -> g.V().group().by(__.valueMap()));
        rejected("groupCount by map", g -> g.V().groupCount().by(__.valueMap()));
        rejected("project map of values", g -> g.V().project("map").by(__.values("name").valueMap()));
        rejected("project step after map", g -> g.V().project("map").by(__.valueMap().select("name")));
        rejected("project values", g -> g.V().values("name").project("a"));
        rejected("project nested sum", g -> g.V().project("a").by(__.values("age").sum()));
        rejected("project nested order", g -> g.V().project("a").by(__.out().order().values("name")));
    }

    private static void checkGroups() {
        same("groupCount elements", g -> g.V().out().groupCount());
        same("groupCount edges", g -> g.E().groupCount());
        same("groupCount label", g -> g.E().groupCount().by(T.label));
        same("groupCount id", g -> g.V().out().groupCount().by(T.id));
        same("groupCount key", g -> g.V().out().groupCount().by("name"));
        same("groupCount missing key", g -> g.V().groupCount().by("age"));
        same("groupCount values", g -> g.V().out().values("name").groupCount());
        same("groupCount mixed values", g -> g.V().values().is(P.neq("x")).groupCount().by());
        same("groupCount traversal", g -> g.V().groupCount().by(__.out().count()));
        same("groupCount first result", g -> g.V().groupCount().by(__.out("LIKES").values("name")));
        same("groupCount list key", g -> g.V().groupCount().by(__.out("LIKES").values("name").fold()));
        same("groupCount element key", g -> g.E().groupCount().by(__.outV()));
        same("groupCount nothing", g -> g.V().hasLabel("Nobody").groupCount().by("name"));
        same("groupCount limit", g -> g.V().order().by("name").limit(2).groupCount().by("name"));
        same("group", g -> g.V().group());
        same("group nothing", g -> g.V().hasLabel("Nobody").group().by("name").by(__.count()));
        same("group elements", g -> g.V().out("LIKES").group().by("name"));
        same("group missing values", g -> g.V().group().by("name").by("age"));
        same("group ids", g -> g.V().out().group().by("name").by(T.id));
        same("group count", g -> g.E().group().by(T.label).by(__.count()));
        same("group traversal count", g -> g.E().group().by(T.label).by(__.inV().out().count()));
        same("group fold", g -> g.V().out().group().by("name").by(__.fold()));
        same("group traversal fold", g -> g.V().out().group().by("name").by(__.out("LIKES").values("name").fold()));
        same("group values", g -> g.V().out().values("name").group());
        same("group values count", g -> g.V().out().values("name").group().by().by(__.count()));
        rejected("group and count", g -> g.V().group().by("name").count());
        sameSequence("group keeps the order", g -> g.V().order().by("name", Order.desc).group().by(T.label).by("name"));
        sameSequence("group keeps the order of a page", g -> g.V().order().by("name").skip(1).limit(2)
                .group().by(T.label).by(__.values("name").fold()));
        rejected("group arbitrary value", g -> g.V().group().by("name").by(__.out()));
        rejected("group side effect", g -> g.V().group("x").by("name"));
        for (String step : List.of("sum", "mean", "min", "max")) {
            // Groups without values are left out, and one double makes the result a double.
            same("group " + step, g -> g.V().group().by(T.label).by(reduced(step, __.values("age"))));
            same("group some " + step, g -> g.V().group().by("name").by(reduced(step, __.values("age"))));
            same("group traversal " + step, g -> g.V().out().group().by("name").by(reduced(step, __.out().values("age"))));
            same("group mixed " + step, g -> g.V().group().by(T.label).by(reduced(step,
                    __.union(__.values("age"), __.constant(0.5)))));
            same("group mixed types " + step, g -> g.V().has("age").group().by("name").by(reduced(step,
                    __.union(__.values("age"), __.constant(0.5)))));
            same("group counts " + step, g -> g.V().out().group().by(T.label).by(reduced(step, __.out().id())));
            same("group nothing " + step, g -> g.V().hasLabel("Nobody").group().by("name").by(reduced(step, __.values("age"))));
            same("group page " + step, g -> g.V().order().by("name").limit(2).group().by(T.label)
                    .by(reduced(step, __.values("age"))));
            same("group unfold " + step, g -> g.V().group().by("name").by(reduced(step, __.values("age"))).unfold());
            same("group select " + step, g -> g.V().out().group().by("name")
                    .by(reduced(step, __.values("age"))).select(Column.values));
            sameSequence("group top " + step, g -> g.V().group().by("name").by(reduced(step, __.values("age")))
                    .order(Scope.local).by(Column.values, Order.desc).limit(Scope.local, 1).unfold());
        }
        for (String step : List.of("min", "max")) {
            same("group text " + step, g -> g.V().group().by(T.label).by(reduced(step, __.values("name"))));
        }
        for (String step : List.of("sum", "mean")) {
            failsAsExpected("group text " + step, g -> g.V().group().by(T.label).by(reduced(step, __.values("name"))));
            // The failure must not get lost in, or become a value of, later steps.
            failsAsExpected("group text keys " + step, g -> g.V().group().by(T.label)
                    .by(reduced(step, __.values("name"))).select(Column.keys));
            failsAsExpected("group text values " + step, g -> g.V().group().by(T.label)
                    .by(reduced(step, __.values("name"))).select(Column.values));
        }
        rejected("group sum of elements", g -> g.V().group().by(T.label).by(__.out().sum()));
    }

    private static void checkCollections() {
        final Scope local = Scope.local;
        same("unfold elements", g -> g.V().unfold());
        same("unfold edges", g -> g.E().unfold().outV());
        same("unfold path", g -> g.V().out().unfold().path());
        same("unfold values", g -> g.V().values().unfold());
        same("unfold ids", g -> g.V().id().unfold().is(P.gte(0)));
        same("fold unfold", g -> g.V().fold().unfold().out().values("name"));
        same("fold unfold edges", g -> g.E().fold().unfold().inV());
        same("fold unfold label", g -> g.V().fold().unfold().as("a").out().select("a"));
        same("fold unfold nothing", g -> g.V().hasLabel("Nobody").fold().unfold());
        same("fold count", g -> g.V().out().fold().count(Scope.local));
        same("fold count nothing", g -> g.V().hasLabel("Nobody").fold().count(Scope.local));
        same("fold dedup count", g -> g.V().out().dedup().fold().count(Scope.local));
        for (int n = 0; n < 3; n++) {
            final int count = n;
            same("fold limit " + n, g -> g.V().order().by("name").values("name").fold().limit(local, count));
            same("fold skip " + n, g -> g.V().order().by("name").values("name").fold().skip(local, count));
            same("fold range " + n, g -> g.V().order().by("name").values("name").fold().range(local, count, 2));
            same("project limit " + n, g -> g.V().project("a", "b").by("name").by("name").limit(local, count));
            same("groupCount limit count " + n, g -> g.V().groupCount().by("name").limit(local, count).count(Scope.local));
        }
        same("fold limit nothing", g -> g.V().hasLabel("Nobody").fold().limit(local, 1));
        same("fold order", g -> g.V().out().values("name").fold().order(local));
        same("fold order desc limit", g -> g.V().values("name").fold().order(local).by(Order.desc).limit(local, 2));
        same("fold order elements", g -> g.V().fold().order(local).by("name", Order.desc));
        same("fold order missing", g -> g.V().fold().order(local).by("age"));
        same("fold order nothing", g -> g.V().hasLabel("Nobody").values("name").fold().order(local));

        same("groupCount unfold", g -> g.V().out().groupCount().by("name").unfold());
        same("groupCount unfold nothing", g -> g.V().hasLabel("Nobody").groupCount().unfold());
        same("groupCount keys", g -> g.V().out().groupCount().by("name").select(Column.keys));
        same("groupCount element keys", g -> g.V().out().groupCount().select(Column.keys));
        same("groupCount no keys", g -> g.V().hasLabel("Nobody").groupCount().select(Column.keys));
        same("groupCount no values", g -> g.V().hasLabel("Nobody").groupCount().select(Column.values));
        same("groupCount values order", g -> g.V().out().groupCount().select(Column.values).order(local));
        same("groupCount keys order", g -> g.V().out().groupCount().by("name").select(Column.keys).order(local).by(Order.desc));
        same("groupCount keys unfold", g -> g.V().out().groupCount().select(Column.keys).unfold());
        same("groupCount values unfold sum", g -> g.V().out().groupCount().select(Column.values).unfold().sum());
        same("groupCount values unfold dedup", g -> g.V().groupCount().by("name").select(Column.values).unfold().dedup());
        same("groupCount unfold keys", g -> g.V().groupCount().by("name").unfold().select(Column.keys));
        same("groupCount unfold values is", g -> g.V().out().groupCount().unfold().select(Column.values).is(P.gt(1)));
        same("groupCount count", g -> g.V().out().groupCount().count(Scope.local));
        same("groupCount count nothing", g -> g.V().hasLabel("Nobody").groupCount().count(Scope.local));
        same("groupCount unfold fold", g -> g.V().hasLabel("Person").limit(1).groupCount().by(T.label).unfold().fold());
        same("groupCount of groupCount", g -> g.V().out().groupCount().unfold().select(Column.values).groupCount());
        same("groupCount order limit", g -> g.V().out().groupCount().by("name")
                .order(local).by(Column.values, Order.desc).by(Column.keys).limit(local, 1));
        sameSequence("groupCount order", g -> g.V().out().groupCount().by("name")
                .order(local).by(Column.values, Order.desc).by(Column.keys, Order.desc).unfold().select(Column.keys));
        sameSequence("groupCount order twice", g -> g.V().out().groupCount().by("name")
                .order(local).by(Column.keys, Order.desc).order(local).by(Column.values).unfold().select(Column.keys));
        sameSequence("groupCount unfold order", g -> g.V().out().groupCount().by(__.values("name")).unfold()
                .order().by(Column.values, Order.desc).by(Column.keys).limit(2));

        same("group unfold", g -> g.V().order().by("name").group().by(T.label).by("name").unfold());
        same("group unfold values", g -> g.V().out().group().by("name").by("name").unfold().select(Column.values));
        same("group unfold elements", g -> g.V().out().group().by("name").unfold().select(Column.values).unfold());
        same("group values unfold twice", g -> g.V().group().by("name").by("age").select(Column.values).unfold().unfold().sum());
        same("group values unfold count", g -> g.V().out().group().by(T.label).select(Column.values).unfold().unfold().count());
        same("group values count", g -> g.V().out().group().by("name").unfold().select(Column.values).count(Scope.local));
        same("group traversal values", g -> g.V().out().group().by("name").by(__.out("LIKES").values("name").fold())
                .unfold().select(Column.values));

        same("group traversal values unfold", g -> g.V().out().group().by("name").by(__.out("LIKES").values("name").fold())
                .select(Column.values).unfold().unfold());
        same("groupCount list keys", g -> g.V().groupCount().by(__.out("LIKES").values("name").fold()).unfold().select(Column.keys));

        same("project unfold", g -> g.V().project("a", "b").by("name").by("age").unfold());
        same("project keys", g -> g.V().project("a", "b").by("name").by("age").select(Column.keys));
        same("project values", g -> g.V().project("a", "b").by("name").by("age").select(Column.values));
        same("project values limit", g -> g.V().project("a", "b").by("name").by().select(Column.values).limit(local, 1));
        same("project count", g -> g.V().project("a", "b").by("name").by("age").count(Scope.local));
        same("project skip missing", g -> g.V().project("a", "b").by("age").by("name").skip(local, 1));
        same("select range", g -> g.V().as("a").out().as("b").select("a", "b").by("name").range(local, 1, 2));
        same("project values sum", g -> g.V().project("age").by("age").select(Column.values).unfold().sum());
        same("project unfold unfold", g -> g.V().project("n", "v", "all").by("name").by().by(__.out("LIKES").fold())
                .unfold().select(Column.values).unfold());
        same("project unfold ages", g -> g.V().project("a", "b").by("age").by(__.out().count()).unfold().select(Column.values).sum());
        same("select values unfold", g -> g.V().as("a").out().as("b").select("a", "b").by("name").select(Column.values).unfold().groupCount());
        same("groupCount list keys count", g -> g.V().groupCount().by(__.out("LIKES").values("name").fold())
                .unfold().select(Column.keys).count(Scope.local));
        same("group folded values sum", g -> g.V().group().by(T.label).by(__.values("age").fold())
                .unfold().select(Column.values).unfold().sum());
        same("project folded count", g -> g.V().project("x").by(__.out().values("name").fold()).select(Column.values).unfold().count(Scope.local));
        same("project folded limit", g -> g.V().order().by("name").project("x").by(__.values("name").fold()).select(Column.values).unfold().limit(local, 1));
        same("project values count", g -> g.V().project("x", "all").by("name").by(__.out().fold()).unfold().select(Column.values).count(Scope.local));
        rejected("count local of elements", g -> g.V().count(Scope.local));
        rejected("order local of a map", g -> g.V().groupCount().by("name").order(local));
        rejected("unfold valueMap", g -> g.V().valueMap().unfold());
        rejected("fold unfold path", g -> g.V().fold().unfold().path());
    }

    private static void checkCoalesce() {
        same("coalesce", g -> g.V().coalesce(__.out("LIKES"), __.out("KNOWS")));
        same("coalesce one", g -> g.V().coalesce(__.out("LIKES")));
        same("coalesce edges", g -> g.V().coalesce(__.outE("LIKES"), __.outE()).otherV());
        same("coalesce values", g -> g.V().coalesce(__.values("age"), __.values("active"), __.values("name")));
        same("coalesce constant", g -> g.V().coalesce(__.values("age"), __.constant("none")));
        same("coalesce filter", g -> g.V().coalesce(__.has("age"), __.out("LIKES")));
        same("coalesce no results", g -> g.V().coalesce(__.out("NONE"), __.out("NOTHING")));
        same("coalesce nothing", g -> g.V().hasLabel("Nobody").coalesce(__.out(), __.identity()));
        same("coalesce nested", g -> g.V().coalesce(__.coalesce(__.values("age"), __.values("nothing")), __.values("name")));
        same("coalesce edge input", g -> g.E().coalesce(__.values("since"), __.constant(0)));
        same("coalesce where", g -> g.V().where(__.coalesce(__.out("LIKES"), __.out("NONE"))).values("name"));
        same("coalesce label", g -> g.V().as("a").coalesce(__.out("LIKES"), __.identity()).as("b").select("a", "b").by("name"));
        same("project coalesce", g -> g.V().project("age").by(__.coalesce(__.values("age"), __.constant(0))));
        same("groupCount coalesce", g -> g.V().groupCount().by(__.coalesce(__.values("age"), __.constant("none"))));
        same("coalesce groupCount", g -> g.V().coalesce(__.out("LIKES"), __.out()).groupCount().by("name"));
        same("optional", g -> g.V().optional(__.out("LIKES")));
        same("optional nested", g -> g.V().optional(__.out("LIKES").optional(__.out("KNOWS"))).values("name"));
        same("optional deep", g -> g.V().optional(__.out().optional(__.out().optional(__.out().optional(__.out().optional(__.out()))))));
        same("optional edges", g -> g.V().outE().optional(__.inV().outE("LIKES")));
        same("coalesce otherV lost", g -> g.V().coalesce(__.outE("LIKES"), __.inE()).inV());
        same("coalesce lists", g -> g.V().coalesce(__.values("nothing"), __.values()));
        same("coalesce parallel edges", g -> g.V().coalesce(__.out("KNOWS"), __.identity()).count());
        same("optional missing", g -> g.V().optional(__.out("NONE")).out());
        same("optional nothing", g -> g.V().hasLabel("Nobody").optional(__.out()));
        for (Object value : new Object[] {1, 2L, 1.5, "x", true}) {
            same("constant " + value, g -> g.V().out().constant(value));
        }
        same("constant missing", g -> g.V().values("age").constant("x"));
        same("constant nothing", g -> g.V().hasLabel("Nobody").constant("x"));
        same("constant dedup", g -> g.V().constant("x").dedup());
        same("constant count", g -> g.V().out().constant("x").count());
        same("constant sum", g -> g.V().out().constant(2).sum());
        same("constant is", g -> g.V().constant(2).is(P.gt(2)));
        same("constant twice", g -> g.V().constant("x").constant("y"));
        same("constant limit", g -> g.V().limit(2).constant("x"));
        same("constant map", g -> g.V().valueMap("name").constant("x"));
        same("constant choose", g -> g.V().choose(__.has("age"), __.constant("yes"), __.constant("no")));
        same("constant union", g -> g.V().union(__.constant(1), __.values("name")));
        same("constant unfold", g -> g.V().groupCount().by("name").unfold().constant(1).sum());
        rejected("constant null", g -> g.V().constant(null));
        rejected("coalesce mixed", g -> g.V().coalesce(__.values("age"), __.out()));
        rejected("coalesce after values", g -> g.V().values("age").coalesce(__.identity(), __.constant(0)));
        rejected("optional value", g -> g.V().optional(__.values("age")));
    }

    private static void checkProperties() {
        same("properties", g -> g.V().properties());
        same("properties key", g -> g.V().properties("name"));
        same("properties keys", g -> g.V().properties("name", "age", "nothing"));
        same("properties key twice", g -> g.V().properties("name", "name"));
        same("properties missing", g -> g.V().properties("nothing"));
        same("properties nothing", g -> g.V().hasLabel("Nobody").properties());
        same("edge properties", g -> g.E().properties());
        same("edge property", g -> g.E().properties("since"));
        same("properties after out", g -> g.V().out().properties("name"));
        same("properties dedup", g -> g.V().out().properties("name").dedup());
        same("properties count", g -> g.V().properties().count());
        same("properties fold", g -> g.V().order().by("name").properties("name").fold());
        same("properties limit", g -> g.V().order().by("name").properties("name").limit(1));
        same("edge properties dedup", g -> g.V().bothE().properties().dedup());
        same("edge properties dedup count", g -> g.E().properties().dedup().count());
        same("property keys", g -> g.V().properties().key());
        same("property key counts", g -> g.V().properties().key().groupCount());
        same("property values", g -> g.V().properties().value());
        same("property values sum", g -> g.V().properties("age").value().sum());
        same("edge property keys", g -> g.E().properties().key().dedup());
        same("vertex properties with literal keys", g -> g.V().properties().hasKey("name", "age").value());
        same("vertex properties with a text key predicate", g -> g.V().properties()
                .hasKey(TextP.startingWith("na")).value());
        same("missing property key", g -> g.V().properties("missing").hasKey("missing").count());
        same("null property key", g -> g.E().properties().hasKey((String) null).count());
        same("null or weight key", g -> g.E().properties().hasKey(null, "weight").value());
        same("mixed literal property values", g -> g.V().properties().hasValue(true, 37, "Alice").key());
        same("mixed predicate property values", g -> g.V().properties()
                .hasValue(P.within(37, "Alice")).key());
        same("property value text predicate", g -> g.V().properties("name")
                .hasValue(TextP.endingWith("ol")).value());
        same("null or matching value", g -> g.V().properties().hasValue(null, "Alice").count());
        same("edge literal value", g -> g.E().properties().hasValue(0.5).key());
        same("filtered edge properties after dedup", g -> g.V().bothE().properties().dedup()
                .hasKey("weight").hasValue(P.lt(1.0)).value());
        same("filtered vertex properties after dedup", g -> g.V().both().properties().dedup()
                .hasKey("age").hasValue(P.gte(37)).value());
        rejected("property filter on vertex", g -> g.V().hasKey("name"));
        rejected("property filter on scalar", g -> g.V().values("name").hasValue("Alice"));
        rejected("properties of properties", g -> g.V().properties().properties());
        rejected("properties order", g -> g.V().properties().order());
        rejected("key of a value", g -> g.V().values("name").key());
    }

    private static void checkTail() {
        final Scope local = Scope.local;
        for (int n = 0; n < 6; n++) {
            final int count = n;
            sameSequence("tail " + n, g -> g.V().order().by("name").tail(count));
            sameSequence("tail desc " + n, g -> g.V().order().by("name", Order.desc).tail(count).values("name"));
            sameSequence("tail values " + n, g -> g.V().out().values("name").order().tail(count));
            sameSequence("tail after values " + n, g -> g.V().order().by("name").values("name").tail(count));
            same("tail count " + n, g -> g.V().order().tail(count).count());
            same("project tail local " + n, g -> g.V().project("a", "b", "c").by("name").by("age").by(__.out().count()).tail(local, count));
            same("fold tail local " + n, g -> g.V().order().by("name").values("name").fold().tail(local, count));
        }
        sameSequence("tail one", g -> g.V().order().by("name").tail());
        sameSequence("tail edges", g -> g.V().hasLabel("Person").outE().order().by(T.id).tail(2));
        sameSequence("tail edges inV", g -> g.E().order().by(T.id).tail(2).inV());
        sameSequence("tail nothing", g -> g.V().hasLabel("Nobody").order().tail(2));
        sameSequence("tail after limit", g -> g.V().order().by("name").limit(2).tail(1));
        sameSequence("tail then limit", g -> g.V().order().by("name").tail(2).limit(1));
        sameSequence("tail twice", g -> g.V().order().by("name").tail(3).tail(2).values("name"));
        sameSequence("tail then filter", g -> g.V().order().by("name").tail(2).has("name", "Bob"));
        sameSequence("tail then order", g -> g.V().order().by("name").tail(2).order().by("name", Order.desc));
        sameSequence("tail dedup", g -> g.V().out().values("name").order().dedup().tail(1));
        sameSequence("tail select", g -> g.V().as("a").out().as("b").order().by("name").by(T.id).tail(1).select("b").by("name"));
        same("tail fold", g -> g.V().order().by("name").tail(2).values("name").fold());
        same("groupCount tail local", g -> g.V().out().groupCount().by("name")
                .order(local).by(Column.values).by(Column.keys).tail(local, 1));
        same("select values tail local", g -> g.V().project("a", "b").by("name").by(T.id).select(Column.values).tail(local));
        same("fold tail local one", g -> g.V().hasLabel("Person").values("age").fold().tail(local, 5));
        same("fold tail local nothing", g -> g.V().hasLabel("Nobody").fold().tail(local));
        same("groupCount tail local count", g -> g.V().groupCount().by("name").tail(local, 2).count(Scope.local));
        sameSequence("tail several keys", g -> g.V().out().order().by(T.label).by("name", Order.desc).tail(3));
        sameSequence("tail second order", g -> g.V().order().by("name").order().by(T.label).tail(2));
        sameSequence("tail missing key", g -> g.V().order().by("age").tail(1));
        rejected("tail after limit without order", g -> g.V().limit(2).tail(1));
        same("tail ordered entries", g -> g.V().groupCount().by("name").order(local).by(Column.keys).unfold().tail(2));
        same("tail fold unfold", g -> g.V().order().by("name").fold().unfold().tail(2));
        rejected("tail after groupCount", g -> g.V().order().by("name").groupCount().by("name").unfold().tail(1));
        rejected("tail without order", g -> g.V().tail(1));
    }

    private static void checkRepeat() {
        for (int n = 1; n <= 6; n++) {
            final int times = n;
            same("repeat out " + n, g -> g.V().repeat(__.out()).times(times).values("name"));
            same("repeat both " + n, g -> g.V().repeat(__.both("KNOWS")).times(Math.min(times, 4)).count());
            same("repeat simplePath " + n, g -> g.V().repeat(__.both().simplePath()).times(times).path());
            same("repeat then simplePath " + n, g -> g.V().repeat(__.out()).times(times).simplePath().path());
            same("repeat then cyclicPath " + n, g -> g.V().repeat(__.out()).times(times).cyclicPath().path().by("name"));
            same("repeat cyclicPath " + n, g -> g.V().repeat(__.out().cyclicPath()).times(times).count());
        }
        same("repeat ten times", g -> g.V().has("name", "Alice").repeat(__.out("LIKES")).times(10).path());
        // Carol has only one outgoing LIKES edge, so the single walk must reuse it at every hop.
        same("repeat count reuses a self-loop", g -> g.V().has("name", "Carol")
                .repeat(__.out("LIKES")).times(8).count());
        same("repeat count after a labeled projection", g -> g.V().repeat(__.out()).times(5).as("a")
                .out("LIKES").as("b").select("a", "b").count());
        same("times before repeat", g -> g.V().times(2).repeat(__.out()).path());
        same("repeat edges", g -> g.V().repeat(__.outE().inV()).times(3).path());
        same("repeat edges simplePath", g -> g.V().repeat(__.bothE().otherV().simplePath()).times(2).path());
        same("repeat in", g -> g.V().repeat(__.in("KNOWS")).times(2));
        same("repeat has", g -> g.V().repeat(__.out().has("name", P.neq("Bob"))).times(2).values("name"));
        same("repeat nested", g -> g.V().repeat(__.repeat(__.out()).times(2)).times(2).path());
        same("repeat twice", g -> g.V().repeat(__.out()).times(2).repeat(__.in()).times(2).count());
        same("repeat union", g -> g.V().repeat(__.union(__.out("KNOWS"), __.out("LIKES"))).times(3).values("name"));
        same("repeat optional", g -> g.V().repeat(__.optional(__.out("LIKES"))).times(3));
        same("repeat label", g -> g.V().repeat(__.out().as("a")).times(2).select("a"));
        same("repeat labels", g -> g.V().as("a").repeat(__.out()).times(2).as("b").select("a", "b").by("name"));
        same("repeat where", g -> g.V().where(__.repeat(__.out("KNOWS")).times(3)));
        same("repeat in union", g -> g.V().union(__.repeat(__.out()).times(2), __.in()));
        same("repeat in by", g -> g.V().project("n").by(__.repeat(__.out()).times(3).count()));
        same("repeat nothing", g -> g.V().hasLabel("Nobody").repeat(__.out()).times(2));
        same("repeat no results", g -> g.V().repeat(__.out("NONE")).times(2));
        same("repeat identity", g -> g.V().repeat(__.identity()).times(3));
        same("repeat dedup", g -> g.V().repeat(__.out()).times(3).dedup());
        same("repeat groupCount", g -> g.V().repeat(__.out()).times(3).groupCount().by("name"));
        same("simplePath start", g -> g.V().simplePath());
        same("cyclicPath start", g -> g.V().cyclicPath());
        same("cyclicPath self-loop", g -> g.V().out("LIKES").cyclicPath().path());
        same("simplePath edges", g -> g.V().outE().inV().outE().inV().simplePath().path());
        same("simplePath parallel edges", g -> g.V().outE("KNOWS").inV().inE("KNOWS").outV().simplePath().path());
        same("simplePath select", g -> g.V().as("a").out().select("a").simplePath());
        same("cyclicPath select", g -> g.V().as("a").out().select("a").cyclicPath());
        same("simplePath twice", g -> g.V().out().simplePath().out().simplePath().path());
        same("simplePath then cyclicPath", g -> g.V().out().simplePath().out().cyclicPath().path());
        same("cyclicPath then simplePath", g -> g.V().out().cyclicPath().out().simplePath());
        rejected("repeat without times", g -> g.V().repeat(__.out()));
        rejected("repeat too often", g -> g.V().repeat(__.out()).times(11));
        rejected("repeat zero times", g -> g.V().repeat(__.out()).times(0));
    }

    private static void checkEmitAndUntil() {
        for (int n = 1; n <= 5; n++) {
            final int times = n;
            same("emit after " + n, g -> g.V().repeat(__.out()).emit().times(times).path());
            same("emit after times " + n, g -> g.V().repeat(__.out()).times(times).emit().path().by("name"));
            same("emit before " + n, g -> g.V().emit().repeat(__.out()).times(times).path());
            same("times emit " + n, g -> g.V().times(times).repeat(__.out()).emit().path());
            same("emit condition " + n, g -> g.V().repeat(__.both("KNOWS")).emit(__.has("name", "Alice")).times(Math.min(times, 4)).path());
            same("emit condition before " + n, g -> g.V().emit(__.out("LIKES")).repeat(__.out()).times(times).path());
            same("until " + n, g -> g.V().repeat(__.out()).until(__.or(__.has("name", "Carol"), __.loops().is(times))).path());
            same("until infix " + n, g -> g.V().repeat(__.out()).until(__.loops().is(times).or().has("name", "Carol")).path());
            same("until before " + n, g -> g.V().until(__.or(__.has("name", "Carol"), __.loops().is(times))).repeat(__.out()).path());
            same("until loops " + n, g -> g.V().repeat(__.out()).until(__.loops().is(times)).path());
            same("until before loops " + n, g -> g.V().until(__.loops().is(times)).repeat(__.out()).path());
            same("until emit " + n, g -> g.V().repeat(__.out()).until(__.or(__.has("name", "Carol"), __.loops().is(times))).emit().path());
            same("until before emit after " + n, g -> g.V().until(__.or(__.has("name", "Carol"), __.loops().is(times))).repeat(__.out()).emit().path());
            same("until before emit condition after " + n, g -> g.V().until(__.or(__.has("name", "Carol"), __.loops().is(times))).repeat(__.out()).emit(__.has("name", "Bob")).path());
            same("emit until before " + n, g -> g.V().emit().until(__.or(__.has("name", "Carol"), __.loops().is(times))).repeat(__.out()).path());
            same("emit before until after " + n, g -> g.V().emit().repeat(__.out()).until(__.or(__.has("name", "Carol"), __.loops().is(times))).path());
            same("emit simplePath " + n, g -> g.V().repeat(__.both().simplePath()).emit().times(times).path());
            same("emit then simplePath " + n, g -> g.V().emit().repeat(__.out()).times(times).simplePath().path());
            same("emit then cyclicPath " + n, g -> g.V().emit().repeat(__.out()).times(times).cyclicPath().path());
        }
        same("until ten loops", g -> g.V().repeat(__.out("LIKES")).until(__.or(__.has("name", "Bob"), __.loops().is(10))).path());
        same("until simplePath", g -> g.V().has("name", "Alice").repeat(__.both().simplePath()).until(__.or(__.has("name", "Carol"), __.loops().is(5))).has("name", "Carol").path().by("name"));
        same("until conditions", g -> g.V().repeat(__.out()).until(__.or(__.has("name", "Carol"), __.out("LIKES"), __.loops().is(3))).path());
        same("emit edges", g -> g.V().repeat(__.outE().inV()).emit().times(3).path().by("name").by(T.label));
        same("emit edges then out", g -> g.V().repeat(__.outE().inV()).emit().times(2).outE().inV().path().by("name").by(T.label));
        same("emit edge traversers", g -> g.E().emit().repeat(__.inV().outE()).times(2).path());
        same("emit edge traversers otherV", g -> g.V().outE().repeat(__.otherV().bothE()).emit().times(2).otherV().path());
        same("times emit to edges", g -> g.V().times(1).repeat((org.apache.tinkerpop.gremlin.process.traversal.Traversal) __.outE()).emit());
        same("emit condition once", g -> g.V().repeat(__.out()).emit(__.has("name", "Bob")).times(1).path());
        same("until condition once", g -> g.V().repeat(__.out()).until(__.or(__.has("name", "Bob"), __.loops().is(1))).path());
        same("emit back", g -> g.V().repeat(__.outE().outV()).emit().times(2).simplePath().path());
        same("emit back cyclicPath", g -> g.V().emit().repeat(__.outE().outV()).times(2).cyclicPath().path());
        same("emit missing key", g -> g.V().emit().repeat(__.out()).times(2).path().by("age"));
        same("emit then out", g -> g.V().emit().repeat(__.out()).times(2).out().path());
        same("emit in filter", g -> g.V().where(__.repeat(__.out("KNOWS")).emit(__.has("name", "Carol")).times(3)).values("name"));
        same("emit after where", g -> g.V().where(__.out("LIKES")).emit().repeat(__.out().where(__.out())).times(3).path());
        same("emit in by", g -> g.V().project("n").by(__.<Vertex>start().emit().repeat(__.out()).times(3).count()));
        same("emit in union", g -> g.V().union(__.repeat(__.out()).emit().times(2), __.in()));
        same("emit union", g -> g.V().repeat(__.union(__.out("KNOWS"), __.out("LIKES"))).emit().times(2));
        same("emit nested", g -> g.V().repeat(__.repeat(__.out()).emit().times(2)).emit().times(2).path());
        same("emit nested before", g -> g.V().emit().repeat(__.<Vertex>start().emit().repeat(__.out()).times(2)).times(2).path());
        same("emit nested simplePath", g -> g.V().emit().repeat(__.<Vertex>start().emit().repeat(__.out().simplePath()).times(2)).times(2).simplePath().path());
        same("emit nested cyclicPath", g -> g.V().emit().repeat(__.<Vertex>start().emit().repeat(__.out()).times(2)).times(2).cyclicPath().path());
        same("emit twice", g -> g.V().repeat(__.out("KNOWS")).emit().times(2).repeat(__.out()).emit().times(2).path());
        same("emit label", g -> g.V().as("a").emit().repeat(__.out()).times(2).as("b").select("a", "b").by("name"));
        same("emit where label", g -> g.V().as("a").repeat(__.out()).emit().times(3).where(P.eq("a")));
        same("emit dedup", g -> g.V().repeat(__.out()).emit().times(3).dedup());
        same("emit count", g -> g.V().emit().repeat(__.both()).times(3).count());
        same("emit group", g -> g.V().emit().repeat(__.out()).times(3).groupCount().by("name"));
        same("emit nothing", g -> g.V().hasLabel("Nobody").emit().repeat(__.out()).times(2).path());
        same("emit no results", g -> g.V().emit().repeat(__.out("NONE")).times(2).path());
        same("emit identity", g -> g.V().emit().repeat(__.identity()).times(2));
        sameSequence("emit order", g -> g.V().emit().repeat(__.out()).times(2).order().by("name").values("name"));
        rejected("emit without limit", g -> g.V().repeat(__.out()).emit());
        rejected("until without limit", g -> g.V().repeat(__.out()).until(__.has("name", "Carol")));
        rejected("emit label inside", g -> g.V().repeat(__.out().as("a")).emit().times(2).select("a"));
    }

    private static void checkMatch() {
        same("match", g -> g.V().match(__.as("a").out().as("b")));
        same("match same pattern twice", g -> g.V().match(__.as("a").out().as("b"), __.as("a").out().as("b")));
        same("match chain", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out().as("c")));
        same("match reversed chain", g -> g.V().match(__.as("b").out("LIKES").as("c"), __.as("a").out("KNOWS").as("b"), __.as("b").in().as("d")));
        same("match cycle", g -> g.V().match(__.as("a").out("KNOWS").as("b"), __.as("b").out("KNOWS").as("a")));
        for (String name : new String[] {"Alice", "Bob", "Carol"}) {
            same("match cycle starts at first " + name, g -> g.V().has("name", name).match(__.as("a").out().as("b"), __.as("b").out("KNOWS").as("a")));
            same("match cycle starts at second " + name, g -> g.V().has("name", name).match(__.as("b").out("KNOWS").as("a"), __.as("a").out().as("b")));
            same("match triangle " + name, g -> g.V().has("name", name).match(__.as("c").in().as("a"), __.as("a").out().as("b"), __.as("b").out().as("c")));
            same("match root " + name, g -> g.V().has("name", name).match(__.as("b").out().as("c"), __.as("c").both().as("b"), __.as("a").both().as("b")));
        }
        same("match self-loop", g -> g.V().match(__.as("a").out().as("a")));
        same("match without end", g -> g.V().match(__.as("a").out()));
        same("match filter", g -> g.V().match(__.as("a").has("name", "Alice"), __.as("a").out().as("b")));
        same("match without end twice", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out()));
        same("match compare", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out().as("c"), __.where("a", P.neq("c"))));
        same("match compare first", g -> g.V().match(__.where("a", P.eq("c")), __.as("a").out().as("b"), __.as("b").out().as("c")));
        same("match not", g -> g.V().match(__.as("a").both().as("b"), __.not(__.as("a").out("KNOWS").as("b"))));
        same("match not without end", g -> g.V().match(__.as("a").both().as("b"), __.not(__.as("b").out("LIKES"))));
        same("match where", g -> g.V().match(__.as("a").out().as("b"), __.where(__.as("b").out("KNOWS").as("a"))));
        same("match where without end", g -> g.V().match(__.as("a").out().as("b"), __.where(__.as("b").out())));
        same("match and", g -> g.V().match(__.as("a").out().as("b"), __.and(__.as("b").out().as("c"), __.as("c").out().as("d"))));
        same("match edges", g -> g.V().match(__.as("a").outE().as("e"), __.as("e").inV().as("b")));
        same("match from edges", g -> g.E().match(__.as("e").outV().as("a"), __.as("e").inV().as("b"), __.as("b").out().as("a")));
        same("match long pattern", g -> g.V().match(__.as("a").out().has("name", P.neq("Alice")).in().as("b")));
        same("match repeat", g -> g.V().match(__.<Vertex>as("a").repeat(__.out()).times(2).as("b"), __.as("b").out("LIKES").as("c")));
        same("match emit", g -> g.V().match(__.<Vertex>as("a").repeat(__.out()).emit().times(3).as("b")));
        same("match union", g -> g.V().match(__.as("a").union(__.out(), __.in()).as("b")));
        same("match where step inside", g -> g.V().match(__.as("a").out().where(__.out("LIKES")).as("b")));
        same("match labels before", g -> g.V().as("a").out().as("b").match(__.as("a").out().as("c"), __.as("b").out().as("c")));
        same("match label before", g -> g.V().as("b").out().match(__.as("a").out().as("b")));
        same("match other label before", g -> g.V().as("z").out().match(__.as("a").out().as("b")).select("z", "a"));
        same("match select one", g -> g.V().match(__.as("a").out().as("b")).select("b"));
        same("match select by", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out().as("c")).select("a", "c").by("name"));
        same("match select out", g -> g.V().match(__.as("a").out().as("b")).select("b").out().values("name"));
        same("match select match", g -> g.V().match(__.as("a").out().as("b")).select("b").match(__.as("b").out().as("c")));
        same("match select as", g -> g.V().match(__.as("a").out().as("b")).select("b").out().as("c").select("a", "c"));
        same("match where after", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out().as("c")).where("a", P.eq("c")));
        same("match where after select", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out().as("c")).where("a", P.neq("c")).select("a", "c"));
        same("match count", g -> g.V().match(__.as("a").out().as("b"), __.as("b").out().as("c")).count());
        same("match count local", g -> g.V().match(__.as("a").out().as("b")).count(Scope.local));
        same("match dedup", g -> g.V().match(__.as("a").out().as("b")).dedup());
        same("match values", g -> g.V().match(__.as("a").out().as("b")).select(Column.values).unfold());
        same("match fold", g -> g.V().match(__.as("a").out().as("b")).fold().count(Scope.local));
        same("match groupCount", g -> g.V().match(__.as("a").out().as("b")).select("b").groupCount().by("name"));
        same("match nothing", g -> g.V().hasLabel("Nobody").match(__.as("a").out().as("b")));
        same("match no results", g -> g.V().match(__.as("a").out("NONE").as("b"), __.as("b").out().as("c")));
        same("match cycle with known label", g -> g.V().as("b").match(__.as("a").out().as("b"), __.as("b").out().as("a")));
        same("match where with known label", g -> g.V().as("b").out().match(__.as("a").out().as("b"), __.where(__.as("b").out("LIKES"))));
        same("match compare with known label", g -> g.V().as("z").out().match(__.as("a").out().as("b"), __.where("z", P.neq("b"))));
        rejected("match chain with known label", g -> g.V().as("b").match(__.as("a").out().as("b"), __.as("b").out().as("c")));
        rejected("match two roots with known label", g -> g.V().as("b").out().match(__.as("a").out().as("c"), __.as("b").out().as("c")));
        same("match edge as vertex", g -> g.V().match(__.as("a").outE().as("a")));
        same("match not edge as vertex", g -> g.V().match(__.as("a").out().as("b"), __.not(__.as("b").outE().as("a"))));
        same("where edge eq vertex", g -> g.V().as("a").outE().as("e").where("a", P.eq("e")));
        same("where edge neq vertex", g -> g.V().as("a").outE().where(P.neq("a")));
        same("match identity select", g -> g.V().match(__.as("a").out().as("b")).identity().select("b"));
        same("match limit select count", g -> g.V().match(__.as("a").out().as("b")).limit(2).select("b").count());
        same("match limit count", g -> g.V().match(__.as("a").out().as("b")).limit(2).count());
        same("match skip select", g -> g.V().match(__.as("a").out().as("b")).skip(0).select("a", "b"));
        same("match range map", g -> g.V().match(__.as("a").out().as("b")).range(0, 100));
        same("match limit local", g -> g.V().match(__.as("a").out().as("b")).limit(Scope.local, 5));
        same("match waits for a label", g -> g.V().match(__.as("a").out().where(P.eq("b")).as("c"), __.as("a").out().as("b")));
        same("match not waits for a label", g -> g.V().match(__.not(__.as("a").out().where(P.eq("b"))), __.as("a").both().as("b")));
        rejected("match two roots", g -> g.V().match(__.as("a").out().as("c"), __.as("b").out().as("c")));
        rejected("match value", g -> g.V().match(__.as("a").values("name").as("b")));
        rejected("match or", g -> g.V().match(__.as("a").out().as("b"), __.or(__.as("b").out("LIKES"), __.as("b").has("name", "Carol"))));
    }

    private static void checkLocal() {
        for (int n = 0; n <= 3; n++) {
            final int size = n;
            same("local limit " + n, g -> g.V().local(__.out().order().by("name").limit(size)).path());
            same("local limit count " + n, g -> g.V().local(__.outE().limit(size)).count());
            same("local skip " + n, g -> g.V().local(__.both().order().by("name").skip(size)).path());
            same("local range " + n, g -> g.V().local(__.both().order().by("name", Order.desc).range(1, 1 + size)).values("name"));
            same("local tail " + n, g -> g.V().local(__.both().order().by("name").tail(size)).path());
            same("local values limit " + n, g -> g.V().local(__.both().values("name").order().limit(size)));
            same("local values tail " + n, g -> g.V().local(__.both().values("name").order().by(Order.desc).tail(size)));
        }
        same("local", g -> g.V().local(__.out()).path());
        same("local identity", g -> g.V().local(__.identity()).path());
        same("local filter", g -> g.V().local(__.has("name", "Bob")));
        same("local filter with traversal", g -> g.V().local(__.where(__.out("LIKES"))).out().path());
        same("local limit self", g -> g.V().local(__.limit(1)));
        same("local limit nothing", g -> g.V().local(__.limit(0)));
        same("local count", g -> g.V().local(__.outE().count()));
        same("local count is", g -> g.V().local(__.outE().count()).is(P.gt(1)));
        same("local count sum", g -> g.V().local(__.out("KNOWS").count()).sum());
        same("local count of nothing", g -> g.V().local(__.out("NONE").count()));
        same("local count values", g -> g.V().local(__.both().values("age").count()));
        same("local count limit", g -> g.V().local(__.both().limit(2).count()));
        same("local count dedup", g -> g.V().local(__.both().dedup().count()));
        same("local count of input", g -> g.V().local(__.count()));
        same("local dedup", g -> g.V().local(__.both().dedup()));
        same("local dedup values", g -> g.V().local(__.both().values("name").dedup()));
        same("local dedup labels", g -> g.V().local(__.bothE().label().dedup()));
        same("local dedup edges", g -> g.V().local(__.bothE().dedup()).inV());
        same("local dedup two hops", g -> g.V().local(__.out().out().dedup()).values("name"));
        same("local dedup order limit", g -> g.V().local(__.both().dedup().order().by("name").limit(1)).values("name"));
        same("local order dedup limit", g -> g.V().local(__.both().order().by("name").dedup().limit(2)).values("name"));
        same("local dedup then out", g -> g.V().local(__.both().dedup().out()).values("name"));
        same("local dedup select", g -> g.V().as("a").local(__.both().dedup()).as("b").select("a", "b").by("name"));
        same("local edge then vertex", g -> g.V().local(__.outE().order().by(T.label).by(T.id).limit(1).inV()).path());
        same("local edges otherV", g -> g.V().local(__.bothE("LIKES")).otherV().path());
        same("local two limits", g -> g.V().local(__.both().order().by("name").limit(3).order().by("name", Order.desc).limit(1)).values("name"));
        same("local order missing key", g -> g.V().local(__.both().order().by("age").limit(1)).values("name"));
        same("local simplePath", g -> g.V().local(__.out().in().simplePath()).path());
        same("local then simplePath", g -> g.V().local(__.out().out()).simplePath().path());
        same("local label", g -> g.V().as("a").local(__.out().as("b")).select("a", "b").by("name").by(T.id));
        same("local label limit", g -> g.V().as("a").local(__.out().order().by("name").limit(1).as("b")).select("a", "b").by("name"));
        same("local nested", g -> g.V().local(__.out().local(__.out().order().by("name").limit(1))).path());
        same("local twice", g -> g.V().local(__.out().order().by("name").limit(1)).local(__.out().order().by("name").limit(1)).path());
        same("local union", g -> g.V().local(__.union(__.out(), __.in()).order().by("name").limit(2)).values("name"));
        same("local repeat", g -> g.V().local(__.repeat(__.out()).emit().times(3).order().by("name").limit(2)).values("name"));
        same("repeat local", g -> g.V().repeat(__.local(__.out().order().by("name").limit(1))).times(3).path());
        same("repeat local emit", g -> g.V().emit().repeat(__.local(__.out().order().by("name", Order.desc).limit(1))).times(3).path());
        same("repeat local dedup", g -> g.V().repeat(__.local(__.both().dedup())).times(3).values("name"));
        same("local in where", g -> g.V().where(__.local(__.out().order().by("name").limit(1)).has("name", "Bob")));
        same("local in where count", g -> g.V().where(__.local(__.out().count()).is(3)));
        same("local in union", g -> g.V().union(__.local(__.out().order().by("name").limit(1)), __.in()));
        same("local in by", g -> g.V().project("n").by(__.local(__.both().dedup()).count()));
        same("local in match", g -> g.V().match(__.as("a").local(__.out().order().by("name").limit(1)).as("b"), __.as("b").out().as("c")));
        same("local on edges", g -> g.E().local(__.bothV().order().by("name").limit(1)).values("name"));
        same("local dedup after", g -> g.V().local(__.out().order().by("name").limit(1)).dedup());
        same("local groupCount", g -> g.V().local(__.out().order().by("name").limit(1)).groupCount().by("name"));
        same("local groupCount of counts", g -> g.V().local(__.out().count()).groupCount());
        same("local constant", g -> g.V().local(__.out().constant("x").limit(1)));
        same("local nothing", g -> g.V().hasLabel("Nobody").local(__.out().count()));
        sameSequence("local then order", g -> g.V().local(__.both().order().by("name").limit(2)).order().by("name").values("name"));
        for (int n = 1; n <= 4; n++) {
            final int filters = n;
            same("local loop after filters " + n, g -> filtered(g, filters).local(__.repeat(__.out()).emit().times(2)).path());
            same("local loop dedup after filters " + n, g -> filtered(g, filters).local(__.repeat(__.out()).emit().times(2).dedup()).values("name"));
            same("local after filters " + n, g -> filtered(g, filters).local(__.out().where(__.out()).order().by("name").limit(1)).path());
        }
        same("local dedup edge label", g -> g.V().local(__.outE().dedup()).as("e").select("e"));
        same("local dedup edge label before", g -> g.V().local(__.outE().as("e").dedup()).select("e"));
        same("local dedup edge label outside", g -> g.V().outE().as("e").local(__.dedup()).select("e"));
        same("local dedup edge labels", g -> g.V().as("a").local(__.bothE().dedup()).as("e").inV().as("b").select("a", "e", "b").by(T.id));
        same("local global limit", g -> g.V().local(__.outE().order(Scope.global).by(T.label).by(T.id).limit(Scope.global, 1)));
        same("local global range", g -> g.V().local(__.both().order().by("name").range(Scope.global, 1, 3)).values("name"));
        same("local global skip", g -> g.V().local(__.both().order().by("name").skip(Scope.global, 1)).values("name"));
        same("local global tail", g -> g.V().local(__.both().order().by("name").tail(Scope.global, 1)).values("name"));
        same("local global count", g -> g.V().local(__.outE().count(Scope.global)));
        for (Order direction : List.of(Order.asc, Order.desc)) {
            same("local count after order " + direction, g -> g.V().local(__.both().order().by("age", direction).count()));
            sameSequence("local order keeps ties " + direction, g -> g.V().has("name", "Alice")
                .local(__.out().order().by("name", direction)).order().by(T.label).values("name"));
            sameSequence("local order then limit " + direction, g -> g.V().has("name", "Alice")
                .local(__.out().order().by("name", direction)).order().by(T.label).limit(1).values("name"));
            sameSequence("local order then steps " + direction, g -> g.V().has("name", "Alice")
                .local(__.outE().order().by(T.label, direction).by(T.id, direction)).inV().order().by(T.label).values("name"));
            sameSequence("local order twice " + direction, g -> g.V().has("name", "Alice")
                .local(__.out().order().by("name", direction)).local(__.out().order().by("name", direction)).order().by(T.label).values("name"));
        }
        same("local order then union", g -> g.V().local(__.out().order().by("name").limit(2)).union(__.out(), __.in()).order().by("name").values("name"));
        same("local order then coalesce", g -> g.V().local(__.out().order().by("name").limit(2)).coalesce(__.out(), __.in()).order().by("name").values("name"));
        same("local order then emit", g -> g.V().local(__.out().order().by("name").limit(2)).repeat(__.out()).emit().times(2).order().by("name").values("name"));
        same("local order then match", g -> g.V().local(__.out().order().by("name").limit(2)).match(__.as("a").out().as("b")).select("b").order().by("name").values("name"));
        same("local dropped key then project", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).project("v").by(__.values("name")));
        same("local dropped key then project count", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).project("n").by(__.out().count()));
        same("local dropped key then group", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).group().by("name").by(__.out().count()));
        same("local dropped key then groupCount", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).groupCount().by(__.label()));
        same("local kept key then project", g -> g.V().local(__.out().order().by("name").dedup()).project("n").by(__.out().count()));
        same("local dropped key then out", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).out().project("n").by(__.out().count()));
        rejected("local dropped key, two dedups, then order", g -> g.V().local(__.outE().order().by(T.id).inV().dedup().dedup()).order().by("name"));
        rejected("local dropped key, later dedup, then order", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).dedup().order().by("name"));
        rejected("local dropped key then order", g -> g.V().local(__.outE().order().by(T.id).inV().dedup()).order().by("name"));
        rejected("local tail without order", g -> g.V().local(__.out().tail(1)));
        rejected("local fold", g -> g.V().local(__.out().fold()));
        rejected("local aggregate", g -> g.V().local(__.aggregate("x")));
        rejected("local after order", g -> g.V().order().local(__.out().limit(1)));
    }

    private static GraphTraversal<Vertex, Vertex> filtered(GraphTraversalSource g, int filters) {
        GraphTraversal<Vertex, Vertex> traversal = g.V();
        for (int n = 0; n < filters; n++) {
            traversal = traversal.where(__.both());
        }
        return traversal;
    }

    private static void checkReductions() {
        same("fold ordered", g -> g.V().order().fold());
        same("fold values", g -> g.V().values("name").order().by(Order.desc).fold());
        same("fold ordered edges", g -> g.E().order().by(T.id).fold());
        same("fold lists", g -> g.V().values("samples").fold());
        same("fold maps", g -> g.V().order().valueMap("name").fold());
        same("fold nothing", g -> g.V().hasLabel("Nobody").fold());
        same("fold limit", g -> g.V().order().by("name").limit(2).fold());
        same("fold zero limit", g -> g.V().limit(0).fold());
        same("fold dedup", g -> g.V().out().values("name").dedup().order().fold());

        for (String key : Arrays.asList("age", "score", "since", "missing")) {
            same("sum " + key, g -> g.V().values(key).sum());
            same("mean " + key, g -> g.V().values(key).mean());
            same("min " + key, g -> g.V().values(key).min());
            same("max " + key, g -> g.V().values(key).max());
        }
        same("sum integers and doubles", g -> g.V().values("age", "score").sum());
        same("mean integers and doubles", g -> g.V().values("age", "score").mean());
        same("min integers and doubles", g -> g.V().values("age", "score").min());
        // The largest value is an integer, but one double makes the result a double.
        same("max integers and doubles", g -> g.V().values("age", "score").max());
        same("sum ids", g -> g.V().out().id().sum());
        same("sum repeated values", g -> g.E().outV().values("age").sum());
        same("sum after dedup", g -> g.E().outV().values("age").dedup().sum());
        same("sum after limit", g -> g.V().id().order().limit(2).sum());
        same("max after skip", g -> g.V().id().order().by(Order.desc).skip(1).max());
        same("min string", g -> g.V().values("name").min());
        same("max string", g -> g.V().values("name").max());
        same("max label", g -> g.E().label().max());
        same("min boolean", g -> g.V().values("active").min());
        failsAsExpected("sum strings", g -> g.V().values("name").sum());
        failsAsExpected("mean strings", g -> g.V().values("name").mean());
        failsAsExpected("sum booleans", g -> g.V().values("active").sum());
        failsAsExpected("min mixed", g -> g.V().values("name", "age").min());
        failsAsExpected("max mixed", g -> g.V().values("active", "age").max());
        failsAsExpected("min lists", g -> g.V().values("samples").min());
        rejected("sum elements", g -> g.V().sum());
        rejected("min maps", g -> g.V().valueMap().min());
        rejected("step after fold", g -> g.V().fold().count());
        rejected("local sum", g -> g.V().values("samples").sum(Scope.local));
    }

    private static void checkElementForms() {
        same("values", g -> g.V().values());
        same("edge values", g -> g.E().values());
        same("values and is", g -> g.V().values().is(P.gt("Alice")));
        same("where values", g -> g.V().outE().where(__.values()).id());
        same("hasLabel eq", g -> g.V().hasLabel(P.eq("Person")).values("name"));
        same("hasLabel neq", g -> g.V().hasLabel(P.neq("Person")).count());
        same("hasLabel neq other", g -> g.V().hasLabel(P.neq("Robot")).values("name"));
        same("hasLabel without", g -> g.V().hasLabel(P.without("Person", "Robot")).count());
        same("hasLabel text", g -> g.V().hasLabel(TextP.startingWith("Per")).values("name"));
        same("hasLabel not text", g -> g.V().hasLabel(TextP.notContaining("erso")).count());
        same("hasLabel range", g -> g.V().hasLabel(P.between("P", "Q")).values("name"));
        same("hasLabel combined", g -> g.V().hasLabel(P.gt("O").and(P.not(P.gt("Q")))).values("name"));
        same("edge hasLabel", g -> g.E().hasLabel("KNOWS").id());
        same("edge hasLabel several", g -> g.E().hasLabel("LIKES", "KNOWS").id());
        same("edge hasLabel predicate", g -> g.V().outE().hasLabel(P.neq("KNOWS")).id());
        same("edge hasLabel text", g -> g.E().hasLabel(TextP.notStartingWith("K")).id());
        same("edge has label, key, value", g -> g.E().has("LIKES", "since", 2020).id());
        same("has T.label", g -> g.V().has(T.label, "Person").values("name"));
        same("has T.label predicate", g -> g.E().has(T.label, P.within("LIKES")).id());
        same("has T.id", g -> g.V().has(T.id, id("Bob")).values("name"));
        same("has T.id predicate", g -> g.V().has(T.id, P.neq(id("Bob"))).values("name"));
        same("bothV", g -> g.E().bothV().values("name"));
        same("bothV after outE", g -> g.V().has("name", "Bob").outE().bothV().values("name"));
        same("bothV after bothE", g -> g.V().bothE("LIKES").bothV().values("name"));
        same("bothV self-loop", g -> g.V().has("name", "Carol").outE("LIKES").bothV().values("name"));
        same("out after bothV", g -> g.E().hasLabel("LIKES").bothV().out("LIKES").values("name"));
        same("bothV filter", g -> g.E().bothV().has("name", P.gt("Alice")).values("name"));
        same("bothV path", g -> g.E().hasLabel("LIKES").bothV().path().by(T.id));
        same("where bothV", g -> g.E().where(__.bothV().has("name", "Alice")).id());
        same("bothV in union", g -> g.V().outE().union(__.bothV(), __.inV()).values("name"));
        same("bothV dedup count", g -> g.E().bothV().dedup().count());
        sameSequence("bothV after order", g -> g.E().order().by(T.id).bothV().values("name"));
        sameSequence("bothV after limit", g -> g.E().order().by(T.id).limit(2).bothV().values("name"));
        // TinkerGraph's order() groups equal traversers, unless path() keeps them apart.
        for (Order order : new Order[] {Order.asc, Order.desc}) {
            sameSequence("bothV ties " + order, g -> g.E().order().by(T.id, order).bothV().order().by(T.label).path().by(T.id));
            sameSequence("bothV ties limit " + order, g -> g.E().order().by(T.id, order).bothV().order().by(T.label).limit(5).path().by(T.id));
        }
        rejected("list as T.id", g -> g.V().has(T.id, Arrays.asList(id("Bob"))));
        rejected("bothV on vertices", g -> g.V().bothV());
        rejected("text on T.id", g -> g.V().has(T.id, TextP.containing("1")));
    }

    private static void checkFilterSteps() {
        same("has key", g -> g.V().has("age").values("name"));
        same("has missing key", g -> g.V().has("missing").count());
        same("edge has key", g -> g.E().has("weight").id());
        same("hasNot", g -> g.V().hasNot("age").values("name"));
        same("hasNot missing key", g -> g.V().hasNot("missing").values("name"));
        same("edge hasNot", g -> g.E().hasNot("weight").id());
        same("has label, key, value", g -> g.V().has("Person", "name", "Bob").values("name"));
        same("has label, key, predicate", g -> g.V().has("Person", "name", P.gt("Alice")).values("name"));
        same("has other label", g -> g.V().has("Robot", "name", "Bob").count());
        same("is value", g -> g.V().values("name").is("Bob"));
        same("is across numeric types", g -> g.V().values("age").is(37.0));
        same("is predicate", g -> g.V().values("name").is(P.gt("Alice")));
        same("is mixed values", g -> g.V().values("name", "age", "active").is(P.gt(1)));
        same("is not across types", g -> g.V().values("name", "age", "samples").is(P.not(P.gt("Alice"))));
        same("is neq list", g -> g.V().values("samples").is(P.neq(1)));
        same("is within", g -> g.V().values("name", "age").is(P.within("Bob", 37)));
        same("is text", g -> g.V().values("name").is(TextP.containing("o")));
        same("is id", g -> g.V().id().is(id("Bob")));
        same("is label", g -> g.E().label().is(P.neq("KNOWS")));
        same("is twice", g -> g.V().values("name").is(P.gt("Alice")).is(P.lt("Carol")));
        same("is keeps duplicates", g -> g.V().out("KNOWS").values("name").is("Bob"));
        same("is and count", g -> g.V().out("KNOWS").values("name").is(P.neq("Bob")).count());
        same("is and dedup", g -> g.V().out("KNOWS").values("name").is(P.gt("Alice")).dedup());
        sameSequence("order and is", g -> g.V().out("KNOWS").values("name").order().by(Order.desc).is(P.neq("Alice")));
        sameSequence("is and order", g -> g.V().out("KNOWS").values("name").is(P.neq("Alice")).order().limit(2));
        sameSequence("limit and is", g -> g.V().values("name").order().limit(2).is(P.gt("Alice")));
        same("is after union", g -> g.V().union(__.values("name"), __.out("LIKES").values("name")).is(P.gt("Alice")));
        same("is in union", g -> g.V().union(__.values("name").is("Bob"), __.values("age", "name").is(P.gt(1))));
        same("where is", g -> g.V().where(__.values("age").is(P.gt(30))).values("name"));
        same("where several values is", g -> g.V().where(__.values("name", "age").is(37)).values("name"));
        same("not is", g -> g.V().not(__.values("age").is(P.gt(30))).values("name"));
        same("choose is", g -> g.V().choose(__.values("name").is("Bob"), __.values("age"), __.values("name")));
        same("filter", g -> g.V().filter(__.out("LIKES")).values("name"));
        same("filter keeps multiplicity", g -> g.V().out("KNOWS").filter(__.has("name", "Bob")).values("name"));
        same("edge filter", g -> g.V().outE().filter(__.inV().has("name", "Bob")).id());
        same("and", g -> g.V().and(__.has("name", P.gt("Alice")), __.out("LIKES")).values("name"));
        same("and one", g -> g.V().and(__.has("age")).values("name"));
        same("or", g -> g.V().or(__.has("age"), __.has("name", "Carol")).values("name"));
        same("or matching both", g -> g.V().or(__.has("name"), __.has("name", "Carol")).values("name"));
        same("or on edges", g -> g.E().or(__.has("weight"), __.outV().has("name", "Bob")).id());
        same("nested and, or", g -> g.V().or(__.and(__.has("name", "Alice"), __.out("KNOWS")), __.not(__.out())).values("name"));
        same("or in where", g -> g.V().where(__.out("KNOWS").or(__.has("age"), __.hasNot("name"))).values("name"));
        same("filter in union", g -> g.V().union(__.filter(__.has("age")).values("name"), __.hasNot("age").id()));
        same("filters in a row", g -> g.V().has("name").or(__.has("age"), __.out("LIKES")).hasNot("active").values("name"));
        same("and after as", g -> g.V().as("a").out("KNOWS").and(__.has("name", "Bob")).select("a").values("name"));
        rejected("infix or", g -> g.V().has("name", "Bob").or().has("name", "Carol"));
        rejected("is on elements", g -> g.V().is(1));
        rejected("is on maps", g -> g.V().valueMap("name").is(1));
        rejected("and on values", g -> g.V().values("age").and(__.is(37)));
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
        for (String step : Arrays.asList("weight", "since")) {
            for (Object value : Arrays.<Object>asList(0.5, 1, 2020, 2020.0, 2019.5, "a")) {
                final String name = step + " and " + value;
                same("gt " + name, g -> g.E().has(step, P.gt(value)).id());
                same("gte " + name, g -> g.E().has(step, P.gte(value)).id());
                same("lt " + name, g -> g.E().has(step, P.lt(value)).id());
                same("lte " + name, g -> g.E().has(step, P.lte(value)).id());
                same("not gt " + name, g -> g.E().has(step, P.not(P.gt(value))).id());
            }
        }
        same("gt string", g -> g.V().has("name", P.gt("Alice")).values("name"));
        same("lte string", g -> g.V().has("name", P.lte("Bob")).values("name"));
        same("gt boolean", g -> g.V().has("active", P.gt(false)).values("name"));
        same("gt boolean and number", g -> g.V().has("active", P.gt(0)).values("name"));
        same("gt adjacent double", g -> g.V().has("score", P.gt(1.0)).values("name"));
        same("between includes the start", g -> g.V().has("age", P.between(37, 40)).values("name"));
        same("between excludes the end", g -> g.V().has("age", P.between(30, 37)).values("name"));
        same("inside", g -> g.V().has("age", P.inside(36, 38)).values("name"));
        same("inside excludes the start", g -> g.V().has("age", P.inside(37, 38)).values("name"));
        same("outside", g -> g.V().has("age", P.outside(38, 40)).values("name"));
        same("outside excludes the bounds", g -> g.V().has("age", P.outside(37, 40)).values("name"));
        same("not between", g -> g.V().has("age", P.not(P.between(38, 40))).values("name"));
        same("and", g -> g.V().has("name", P.gt("Alice").and(P.lt("Carol"))).values("name"));
        same("or", g -> g.V().has("name", P.eq("Alice").or(P.gt("Bob"))).values("name"));
        same("or across types", g -> g.V().has("name", P.gt(1).or(P.eq("Bob"))).values("name"));
        same("nested", g -> g.V().has("name", P.not(P.eq("Bob").or(P.gt("Bob").and(P.neq("Dan"))))).values("name"));
        same("not and across types", g -> g.V().has("name", P.not(P.gt(1).and(P.eq("Bob")))).values("name"));
        same("not or across types", g -> g.V().has("name", P.not(P.gt(1).or(P.eq("Bob")))).values("name"));
        same("not not", g -> g.V().has("name", P.not(P.not(P.gt("Alice")))).values("name"));
        same("not outside across types", g -> g.V().has("name", P.not(P.outside(1, 2))).values("name"));
        same("not range on list", g -> g.V().has("samples", P.not(P.gt(1))).values("name"));
        same("not range skips missing", g -> g.V().has("missing", P.not(P.gt(1))).count());
        same("not empty within", g -> g.V().has("age", P.not(P.within())).values("name"));
        same("not empty without", g -> g.V().has("age", P.not(P.without())).values("name"));
        same("hasId range", g -> g.V().hasId(P.gte(bob)).values("name"));
        same("notStartingWith", g -> g.V().has("name", TextP.notStartingWith("A")).values("name"));
        same("notEndingWith", g -> g.V().has("name", TextP.notEndingWith("ol")).values("name"));
        same("notContaining", g -> g.V().has("name", TextP.notContaining("o")).values("name"));
        same("notContaining on missing", g -> g.V().has("missing", TextP.notContaining("o")).count());
        same("text and comparison", g -> g.V().has("name", TextP.containing("o").and(P.gt("Bob"))).values("name"));
        same("filter inside where", g -> g.V().where(__.out("KNOWS").has("name", P.gt("Alice"))).values("name"));
        equal("negated text on non-string", 0L, actual.V().has("age", TextP.notContaining("9")).count().next());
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
        for (int hops = 1; hops <= 3; hops++) {
            for (int size = 1; size <= 4; size++) {
                final int depth = hops;
                final int limit = size;
                final Function<GraphTraversalSource, GraphTraversal<?, ?>> walk = g -> {
                    GraphTraversal<Vertex, Vertex> vertices = g.V();
                    for (int hop = 0; hop < depth; hop++) {
                        vertices = vertices.both();
                    }
                    return vertices.order().by("name", Order.desc).limit(limit).values("name");
                };
                sameSequence("order, limit " + limit + " after " + depth + " hops", walk);
                sameSequence("order, range after " + depth + " hops", g -> g.V().out().in().order().by("name").range(limit, limit + depth).values("name"));
                sameSequence("order values, limit after " + depth + " hops", g -> g.V().both().out().values("name").order().by(Order.desc).limit(limit));
                sameSequence("order edges, limit " + limit, g -> g.V().out().bothE().order().by(T.id).limit(limit).id());
                sameSequence("order, large limit " + limit, g -> g.V().both().out().order().by("name").range(limit, 5000).values("name"));
                sameSequence("order, limit, count " + limit, g -> g.V().both().out().order().by("name").limit(limit).count());
            }
        }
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

    /** The driver sends requests on a new connection before its authentication completes. */
    private static void checkConcurrentFirstRequests() {
        for (int concurrent : new int[] {2, 4, 16, 64}) {
            final Cluster fresh = Cluster.build("127.0.0.1")
                    .port(Integer.parseInt(System.getenv().getOrDefault("FALKORGREMLIN_TEST_GREMLIN_PORT", "18182")))
                    .credentials("default", "secret")
                    .create();
            try {
                final GraphTraversalSource g = traversal().withRemote(DriverRemoteConnection.using(fresh));
                final List<CompletableFuture<Long>> results = new ArrayList<>();
                for (int i = 0; i < concurrent; i++) {
                    results.add(g.V().count().promise(t -> t.next()));
                }
                for (CompletableFuture<Long> result : results) {
                    equal(concurrent + " concurrent first requests", 3L, result.join());
                }
            } finally {
                fresh.close();
            }
        }
    }

    /** Lets branches return different types, which the Java signatures of union() and choose() do not allow. */
    @SuppressWarnings("unchecked")
    private static <A, B> GraphTraversal<A, B> any(GraphTraversal<?, ?> traversal) {
        return (GraphTraversal<A, B>) traversal;
    }

    private static void checkPathsAndBranches() {
        same("select one", g -> g.V().as("a").out("KNOWS").select("a"));
        same("select one by", g -> g.V().as("a").out("KNOWS").select("a").by("name"));
        same("select one by missing", g -> g.V().as("a").out().select("a").by("age"));
        same("select one by id", g -> g.V().as("a").out().select("a").by(T.id));
        same("select then traverse", g -> g.V().as("a").out("LIKES").select("a").out("KNOWS").values("name"));
        same("select pairs", g -> g.V().as("a").out().as("b").select("a", "b"));
        same("select pairs by", g -> g.V().as("a").out().as("b").select("a", "b").by("name"));
        same("select pairs by two", g -> g.V().as("a").out().as("b").select("a", "b").by("name").by("age"));
        same("select edge", g -> g.V().as("a").outE().as("e").inV().as("b").select("a", "e", "b"));
        same("select edge by label", g -> g.V().as("a").bothE().as("e").select("e", "a").by(T.label).by(T.id));
        same("select typed values", g -> g.V().as("a").as("b").select("a", "b").by("score").by("samples"));
        same("select two labels on one step", g -> g.V().as("a", "b").select("a", "b").by("name").by(T.label));
        same("select reused label", g -> g.V().as("a").out().as("a").select("a").values("name"));
        same("select dedup", g -> g.V().as("a").out("KNOWS").as("b").select("a", "b").by("name").dedup());
        same("select count", g -> g.V().as("a").both().as("b").select("a", "b").count());
        same("path", g -> g.V().path());
        same("path out", g -> g.V().as("a").out().as("b", "c").out().path());
        same("path edges", g -> g.V().outE().inV().path());
        same("path undirected edges", g -> g.V().bothE().otherV().path());
        same("path endpoint", g -> g.V().bothE().outV().path());
        same("path edge start", g -> g.E().as("e").inV().path());
        same("path by", g -> g.V().out().out().path().by("name"));
        same("path by missing", g -> g.V().out().path().by("name").by("age"));
        same("path by round robin", g -> g.V().outE().inV().path().by("name").by(T.label));
        same("path after select", g -> g.V().as("a").out().select("a").path().by("name"));
        same("path after filter", g -> g.V().out().has("name", "Bob").path().by("name"));
        sameSequence("ordered path", g -> g.V().order().by("name", Order.desc).limit(2).path().by("name"));

        same("where out", g -> g.V().where(__.out("KNOWS")).values("name"));
        same("where keeps multiplicity", g -> g.V().out().where(__.out()).values("name"));
        same("where two hops", g -> g.V().both().where(__.both().both()).values("name"));
        same("where nested filter", g -> g.V().where(__.out("KNOWS").has("name", "Carol")).values("name"));
        same("where values", g -> g.V().where(__.values("age")).values("name"));
        same("where not", g -> g.V().where(__.not(__.out("KNOWS"))).values("name"));
        same("not", g -> g.V().not(__.in("KNOWS")).values("name"));
        same("consecutive where", g -> g.V().where(__.out("KNOWS")).where(__.in("KNOWS").has("age", 37)).values("name"));
        same("where then traverse", g -> g.V().where(__.outE("LIKES")).out("KNOWS").values("name"));
        same("where on edges", g -> g.V().outE().where(__.inV().has("name", "Bob")).id());
        same("where never matches", g -> g.V().where(__.out("NOPE")).count());
        same("where eq", g -> g.V().as("a").out().out().where(P.eq("a")).values("name"));
        same("where neq", g -> g.V().as("a").both().both().where(P.neq("a")).values("name"));
        same("where labels", g -> g.V().as("a").out().as("b").in().as("c").where("a", P.neq("c")).select("a", "b", "c").by("name"));
        same("where matches distinct vertices by property", g -> g.V().has("name", "Alice").as("a")
                .out("LIKES").where(P.eq("a")).by("department").values("name"));
        same("where compares two vertex labels by property", g -> g.V().has("name", "Alice").as("a")
                .out("LIKES").as("b").where("a", P.eq("b")).by("department").values("name"));
        same("where matches unequal vertex properties", g -> g.V().has("name", "Alice").as("a")
                .out("LIKES").where(P.neq("a")).by("name").values("name"));
        same("where skips missing current property", g -> g.V().has("name", "Alice").as("a")
                .out("KNOWS").where(P.neq("a")).by("department").count());
        same("where skips missing labeled property", g -> g.V().has("name", "Bob").as("a")
                .out("KNOWS").where(P.eq("a")).by("department").count());
        same("where skips missing properties on both operands", g -> g.V().as("a").out()
                .where(P.eq("a")).by("missing").count());
        same("where matches distinct edges by property", g -> g.V().has("name", "Alice").outE("KNOWS").as("a")
                .outV().outE("KNOWS").where(P.eq("a")).by("channel").id());
        same("where still compares edge identity without by", g -> g.V().has("name", "Alice").outE("KNOWS").as("a")
                .outV().outE("KNOWS").where(P.eq("a")).id());
        same("where matches unequal edge properties and skips missing current properties",
                g -> g.V().has("name", "Alice").outE("KNOWS").as("a")
                        .inV().outE("KNOWS").where(P.neq("a")).by("channel").id());
        same("where skips missing labeled edge property", g -> g.E().hasLabel("LIKES").as("a")
                .outV().outE("KNOWS").where(P.neq("a")).by("channel").id());
        same("labeled where by inside filter", g -> g.V().as("a")
                .filter(__.out("LIKES").where(P.eq("a")).by("department")).values("name"));
        same("labeled where by inside repeat", g -> g.V().has("name", "Alice").as("a")
                .repeat(__.out("LIKES").where(P.eq("a")).by("department")).times(2).values("name"));
        same("labeled where by inside local", g -> g.V().as("a")
                .local(__.out("KNOWS").where(P.neq("a")).by("name")).values("name"));

        same("union", g -> g.V().union(__.out("KNOWS"), __.in("KNOWS")).values("name"));
        same("union repeated branch", g -> g.V().union(__.out(), __.out()).values("name"));
        same("union identity", g -> g.V().union(__.identity(), __.out("LIKES")).id());
        same("union empty branch", g -> g.V().union(__.out("NOPE"), __.out("LIKES")).values("name"));
        same("union all empty", g -> g.V().union(__.out("NOPE")).count());
        same("union duplicate traversers", g -> g.V().out().union(__.out(), __.identity()).values("name"));
        same("union edges", g -> g.V().union(__.outE("KNOWS"), __.bothE("LIKES")).elementMap());
        same("union edges inV", g -> g.V().union(__.outE("KNOWS"), __.inE("LIKES")).inV().values("name"));
        same("union edge ids", g -> g.V().union(__.outE().id(), __.inE().id()));
        same("union edge properties", g -> g.V().union(__.outE().values("since"), __.bothE().values("since")));
        same("union edges to vertices", g -> g.V().union(__.outE().inV(), __.bothE().otherV()).values("name"));
        same("choose edge labels", g -> g.V().choose(__.out("KNOWS"), __.outE().label(), __.inE().label()));
        same("union edges otherV", g -> g.V().union(__.outE("KNOWS"), __.inE("KNOWS"), __.bothE("LIKES")).otherV().values("name"));
        same("nested union otherV", g -> g.V().bothE().union(__.identity(), __.union(__.identity(), __.identity())).otherV().values("name"));
        same("choose edges otherV", g -> g.V().choose(__.out("KNOWS"), __.outE(), __.inE()).otherV().values("name"));
        same("union values", g -> g.V().union(__.values("name", "age"), __.out().values("name"), __.values("score")));
        same("union ids and labels", g -> g.V().union(__.id(), any(__.label())));
        same("union then traverse", g -> g.V().union(__.out("KNOWS"), __.identity()).out("LIKES").values("name"));
        same("union keeps labels", g -> g.V().as("a").union(__.out("KNOWS"), __.in("KNOWS")).as("b").select("a", "b").by("name"));
        same("nested union", g -> g.V().union(__.union(__.out(), __.in()).where(__.out("LIKES")), __.identity()).values("name"));
        sameSequence("union order", g -> g.V().union(__.out(), __.in()).order().by("name").limit(5).values("name"));
        same("union dedup", g -> g.V().union(__.out(), __.in()).dedup());

        same("choose", g -> g.V().choose(__.out("KNOWS"), __.out("KNOWS"), __.identity()).values("name"));
        same("choose without else", g -> g.V().choose(__.has("name", "Bob"), __.out("KNOWS")).values("name"));
        same("choose values", g -> g.V().choose(__.values("age"), __.values("age"), __.values("name")));
        same("choose empty branch", g -> g.V().choose(__.hasLabel("Person"), __.out("NOPE"), __.identity()).count());
        same("choose duplicates", g -> g.V().out().choose(__.out("KNOWS"), __.out("KNOWS"), __.identity()).values("name"));
        same("nested choose", g -> g.V().choose(__.not(__.out("KNOWS")), any(__.choose(__.in("LIKES"), any(__.label()), any(__.id()))), __.values("name")));
        rejected("limit in branch", g -> g.V().union(__.out().limit(1), __.identity()));
        rejected("mixed branch types", g -> g.V().union(__.outE(), any(__.out())));
    }

    /**
     * Like {@link #same}, but the result order must match too. LazyBarrierStrategy is disabled for the reference
     * because its bulking groups equal traversers and so reorders results after order().
     */
    /** The values combined by the step {@code sum}, {@code mean}, {@code min}, or {@code max}. */
    @SuppressWarnings({"unchecked", "rawtypes"})
    private static <S> GraphTraversal<S, ?> reduced(String step, GraphTraversal<S, ?> values) {
        final GraphTraversal raw = values;
        switch (step) {
            case "sum": return raw.sum();
            case "mean": return raw.mean();
            case "min": return raw.min();
            case "max": return raw.max();
            default: throw new IllegalArgumentException(step);
        }
    }

    private static void sameSequence(String name, Function<GraphTraversalSource, GraphTraversal<?, ?>> traversal) {
        final List<String> expectedValues = new ArrayList<>();
        traversal.apply(expected.withoutStrategies(LazyBarrierStrategy.class)).forEachRemaining(value -> expectedValues.add(canonical(value)));
        final List<String> actualValues = new ArrayList<>();
        traversal.apply(actual).forEachRemaining(value -> actualValues.add(canonical(value)));
        if (!expectedValues.equals(actualValues)) {
            throw new AssertionError(name + " differs: expected " + expectedValues + ", got " + actualValues);
        }
    }

    /** Both servers accept the traversal and fail when they run it. */
    private static void failsAsExpected(String name, Function<GraphTraversalSource, GraphTraversal<?, ?>> traversal) {
        for (GraphTraversalSource source : Arrays.asList(expected, actual)) {
            try {
                final List<?> result = traversal.apply(source).toList();
                throw new AssertionError(name + " should fail, got " + result);
            } catch (RuntimeException failure) {
                if (source == actual && !String.valueOf(failure.getMessage()).contains("require")) {
                    throw failure;
                }
            }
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
        final Object alice = id("Alice");
        graph.addVertex(T.id, alice, T.label, "Person", "name", "Alice", "active", true, "department", "sales",
                "score", 1.0000000000000002, "samples", Arrays.asList(1, 1.0000000000000002),
                "wide", 9.223372036854776e18, "widened", 0.10000000149011612);
        graph.addVertex(T.id, id("Bob"), T.label, "Person", "name", "Bob", "age", 37);
        graph.addVertex(T.id, id("Carol"), T.label, "Person", "name", "Carol", "department", "sales");
        for (Edge edge : remote.E().toList()) {
            final Vertex out = graph.vertices(edge.outVertex().id()).next();
            final Vertex in = graph.vertices(edge.inVertex().id()).next();
            if ("LIKES".equals(edge.label()) && !out.equals(in)) {
                out.addEdge(edge.label(), in, T.id, edge.id(), "weight", 0.5, "since", 2020);
            } else if ("KNOWS".equals(edge.label()) && (alice.equals(out.id()) || alice.equals(in.id()))) {
                out.addEdge(edge.label(), in, T.id, edge.id(), "channel", alice.equals(out.id()) ? "work" : "home");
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
        if (value instanceof Path) {
            final Path path = (Path) value;
            final List<String> steps = new ArrayList<>();
            for (int i = 0; i < path.size(); i++) {
                steps.add(new TreeSet<>(path.labels().get(i)) + canonical(path.objects().get(i)));
            }
            return "path" + steps;
        }
        if (value instanceof Map) {
            final List<String> entries = new ArrayList<>();
            for (Map.Entry<?, ?> entry : ((Map<?, ?>) value).entrySet()) {
                entries.add(canonical(entry.getKey()) + "=" + canonical(entry.getValue()));
            }
            Collections.sort(entries);
            return "{" + String.join(", ", entries) + "}";
        }
        // GraphBinary sends a single entry as a map.
        if (value instanceof Map.Entry) {
            final Map.Entry<?, ?> entry = (Map.Entry<?, ?>) value;
            return "{" + canonical(entry.getKey()) + "=" + canonical(entry.getValue()) + "}";
        }
        if (value instanceof Set) {
            return "set" + canonicalize(new ArrayList<>((Set<?>) value));
        }
        if (value instanceof Collection) {
            final List<String> items = new ArrayList<>();
            for (Object item : (Collection<?>) value) {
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
        // Property IDs differ between the graphs.
        if (value instanceof Property) {
            final Property<?> property = (Property<?>) value;
            return (value instanceof VertexProperty ? "vp[" : "p[") + property.key() + "=" + canonical(property.value()) + "]";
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
