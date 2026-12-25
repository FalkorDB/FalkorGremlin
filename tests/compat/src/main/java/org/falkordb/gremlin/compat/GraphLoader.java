package org.falkordb.gremlin.compat;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.apache.tinkerpop.gremlin.structure.Edge;
import org.apache.tinkerpop.gremlin.structure.Graph;
import org.apache.tinkerpop.gremlin.structure.Property;
import org.apache.tinkerpop.gremlin.structure.Vertex;
import org.apache.tinkerpop.gremlin.structure.VertexProperty;
import redis.clients.jedis.Jedis;
import redis.clients.jedis.commands.ProtocolCommand;

/** Replaces the configured FalkorDB graph with a copy of a TinkerPop graph. */
final class GraphLoader {
    private static final ProtocolCommand GRAPH_QUERY = () -> "GRAPH.QUERY".getBytes(StandardCharsets.UTF_8);
    private static final ProtocolCommand GRAPH_DELETE = () -> "GRAPH.DELETE".getBytes(StandardCharsets.UTF_8);
    private static final int BATCH = 500;

    private final Jedis jedis;
    private final String graph;

    GraphLoader(final Jedis jedis, final String graph) {
        this.jedis = jedis;
        this.graph = graph;
    }

    void clear() {
        try {
            jedis.sendCommand(GRAPH_DELETE, graph);
        } catch (RuntimeException ignored) {
            // The graph key may not exist yet.
        }
        // Materialize an empty graph so read-only traversals see an existing graph.
        query("CREATE (n:__compat_seed) DELETE n");
    }

    /** Validates the whole graph before writing so unsupported data never leaves a partial copy. */
    void replaceWith(final Graph source) {
        final Map<String, List<Object[]>> verticesByLabel = new LinkedHashMap<>();
        final List<Object> vertexOrder = new ArrayList<>();
        source.vertices().forEachRemaining(v -> {
            verticesByLabel.computeIfAbsent(v.label(), k -> new ArrayList<>())
                    .add(new Object[]{v.id(), vertexProperties(v)});
            vertexOrder.add(v.id());
        });
        final Map<String, List<Object[]>> edgesByLabel = new LinkedHashMap<>();
        source.edges().forEachRemaining(e -> edgesByLabel.computeIfAbsent(e.label(), k -> new ArrayList<>())
                .add(new Object[]{e.outVertex().id(), e.inVertex().id(), edgeProperties(e)}));

        clear();
        final Map<Object, Long> ids = new LinkedHashMap<>();
        for (Map.Entry<String, List<Object[]>> entry : verticesByLabel.entrySet()) {
            for (List<Object[]> batch : batches(entry.getValue())) {
                final StringBuilder rows = new StringBuilder("[");
                for (Object[] row : batch) {
                    if (rows.length() > 1) rows.append(',');
                    rows.append(literal(row[1]));
                }
                rows.append(']');
                final List<Object> created = rows(query("CYPHER rows=" + rows
                        + " UNWIND $rows AS p CREATE (n:" + label(entry.getKey()) + ") SET n += p RETURN id(n)"));
                for (int i = 0; i < batch.size(); i++) {
                    ids.put(batch.get(i)[0], (Long) ((List<?>) created.get(i)).get(0));
                }
            }
        }
        for (Map.Entry<String, List<Object[]>> entry : edgesByLabel.entrySet()) {
            for (List<Object[]> batch : batches(entry.getValue())) {
                final StringBuilder rows = new StringBuilder("[");
                for (Object[] row : batch) {
                    if (rows.length() > 1) rows.append(',');
                    rows.append("{s:").append(ids.get(row[0])).append(",t:").append(ids.get(row[1]))
                            .append(",p:").append(literal(row[2])).append('}');
                }
                rows.append(']');
                query("CYPHER rows=" + rows + " UNWIND $rows AS r MATCH (a), (b) WHERE id(a) = r.s AND id(b) = r.t"
                        + " CREATE (a)-[e:" + label(entry.getKey()) + "]->(b) SET e += r.p");
            }
        }
    }

    private Object query(final String cypher) {
        return jedis.sendCommand(GRAPH_QUERY, graph, cypher);
    }

    private static List<Object> rows(final Object reply) {
        final List<?> outer = (List<?>) reply;
        @SuppressWarnings("unchecked")
        final List<Object> rows = (List<Object>) outer.get(1);
        final List<Object> values = new ArrayList<>(rows.size());
        for (Object row : rows) {
            values.add(row);
        }
        return values;
    }

    private static <T> List<List<T>> batches(final List<T> items) {
        final List<List<T>> batches = new ArrayList<>();
        for (int i = 0; i < items.size(); i += BATCH) {
            batches.add(items.subList(i, Math.min(items.size(), i + BATCH)));
        }
        return batches;
    }

    private static Map<String, Object> vertexProperties(final Vertex vertex) {
        final Map<String, Object> props = new LinkedHashMap<>();
        final Iterator<VertexProperty<Object>> it = vertex.properties();
        while (it.hasNext()) {
            final VertexProperty<Object> vp = it.next();
            if (props.containsKey(vp.key())) {
                throw new UnsupportedDatasetException("multi-properties are not representable in FalkorDB");
            }
            if (vp.properties().hasNext()) {
                throw new UnsupportedDatasetException("meta-properties are not representable in FalkorDB");
            }
            props.put(vp.key(), value(vp.value()));
        }
        return props;
    }

    private static Map<String, Object> edgeProperties(final Edge edge) {
        final Map<String, Object> props = new LinkedHashMap<>();
        final Iterator<Property<Object>> it = edge.properties();
        while (it.hasNext()) {
            final Property<Object> p = it.next();
            props.put(p.key(), value(p.value()));
        }
        return props;
    }

    private static Object value(final Object value) {
        if (value instanceof String || value instanceof Boolean) return value;
        if (value instanceof Byte || value instanceof Short || value instanceof Integer || value instanceof Long) {
            return ((Number) value).longValue();
        }
        if (value instanceof Float || value instanceof Double) {
            final double d = ((Number) value).doubleValue();
            if (Double.isFinite(d)) return d;
        }
        if (value instanceof List) {
            final List<Object> items = new ArrayList<>();
            for (Object item : (List<?>) value) items.add(value(item));
            return items;
        }
        throw new UnsupportedDatasetException("property value type "
                + (value == null ? "null" : value.getClass().getSimpleName()) + " is not representable in FalkorDB");
    }

    private static String label(final String label) {
        return '`' + label.replace("`", "``") + '`';
    }

    private static String literal(final Object value) {
        if (value instanceof String) {
            return '\'' + ((String) value).replace("\\", "\\\\").replace("'", "\\'") + '\'';
        }
        if (value instanceof Map) {
            final StringBuilder out = new StringBuilder("{");
            for (Map.Entry<?, ?> entry : ((Map<?, ?>) value).entrySet()) {
                if (out.length() > 1) out.append(',');
                out.append(label((String) entry.getKey())).append(':').append(literal(entry.getValue()));
            }
            return out.append('}').toString();
        }
        if (value instanceof List) {
            final StringBuilder out = new StringBuilder("[");
            for (Object item : (List<?>) value) {
                if (out.length() > 1) out.append(',');
                out.append(literal(item));
            }
            return out.append(']').toString();
        }
        return String.valueOf(value);
    }
}
