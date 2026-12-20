package org.falkordb.gremlin.compat;

import java.util.NoSuchElementException;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.concurrent.CompletableFuture;
import org.apache.tinkerpop.gremlin.driver.exception.ResponseException;
import org.apache.tinkerpop.gremlin.jsr223.JavaTranslator;
import org.apache.tinkerpop.gremlin.process.remote.RemoteConnection;
import org.apache.tinkerpop.gremlin.process.remote.RemoteConnectionException;
import org.apache.tinkerpop.gremlin.process.remote.traversal.AbstractRemoteTraversal;
import org.apache.tinkerpop.gremlin.process.remote.traversal.RemoteTraversal;
import org.apache.tinkerpop.gremlin.process.traversal.Bytecode;
import org.apache.tinkerpop.gremlin.process.traversal.TraversalSideEffects;
import org.apache.tinkerpop.gremlin.process.traversal.Traverser;
import org.apache.tinkerpop.gremlin.process.traversal.dsl.graph.GraphTraversalSource;
import org.apache.tinkerpop.gremlin.structure.Graph;
import org.apache.tinkerpop.gremlin.structure.io.binary.DataType;

/**
 * Wraps the driver connection to record how FalkorGremlin answered each traversal. While an empty-graph scenario
 * runs its "graph initializer", traversals are applied to a local TinkerGraph that is copied to FalkorDB before the
 * scenario's real traversal is sent, so initializers do not depend on FalkorGremlin's write subset.
 */
final class RecordingRemoteConnection implements RemoteConnection {
    static final int REJECTED = 498;
    static final int SERVER_ERROR = 500;
    private static final Pattern GRAPHBINARY_TYPE = Pattern.compile("GraphBinary type 0x([0-9a-fA-F]{2})");
    private static final Set<String> MUTATING_STEPS =
            Set.of("addV", "addE", "property", "drop", "mergeV", "mergeE", "io", "call");

    private final RemoteConnection delegate;
    private final FalkorWorld world;

    RecordingRemoteConnection(final RemoteConnection delegate, final FalkorWorld world) {
        this.delegate = delegate;
        this.world = world;
    }

    @Override
    public <E> CompletableFuture<RemoteTraversal<?, E>> submitAsync(final Bytecode bytecode)
            throws RemoteConnectionException {
        if (ScenarioState.inInitializer) {
            final Graph mirror = world.initializerGraph();
            final GraphTraversalSource local = mirror.traversal();
            JavaTranslator.of(local).translate(bytecode).iterate();
            ScenarioState.initializerPendingSync = true;
            return CompletableFuture.completedFuture(new Recorded<>(null));
        }
        world.syncInitializer();
        if (mutates(bytecode)) world.markDirty();
        ScenarioState.requests++;
        final CompletableFuture<RemoteTraversal<?, E>> future;
        try {
            future = delegate.submitAsync(bytecode);
        } catch (RemoteConnectionException | RuntimeException e) {
            throw record(e);
        }
        return future.handle((traversal, error) -> {
            if (error != null) throw record(error);
            return new Recorded<>(traversal);
        });
    }

    @Override
    public void close() throws Exception {
        delegate.close();
    }

    private static boolean mutates(final Bytecode bytecode) {
        for (Bytecode.Instruction instruction : bytecode.getStepInstructions()) {
            if (MUTATING_STEPS.contains(instruction.getOperator())) return true;
            for (Object argument : instruction.getArguments()) {
                if (argument instanceof Bytecode && mutates((Bytecode) argument)) return true;
            }
        }
        return false;
    }

    static RuntimeException record(final Throwable error) {
        for (Throwable cause = error; cause != null; cause = cause.getCause()) {
            if (cause instanceof ResponseException) {
                final ResponseException response = (ResponseException) cause;
                final String message = response.getResponseStatusCode().getValue() + " "
                        + nameGraphBinaryType(response.getMessage());
                final int status = response.getResponseStatusCode().getValue();
                if (status == REJECTED) {
                    ScenarioState.recordRejection(message);
                } else if (status == SERVER_ERROR) {
                    ScenarioState.recordServerError(message);
                } else {
                    // e.g. 401: a harness/configuration failure, not a traversal outcome.
                    ScenarioState.recordUnexpectedStatus(message);
                }
                return error instanceof RuntimeException ? (RuntimeException) error : new IllegalStateException(error);
            }
        }
        // No server response: the connection, timeout or response decoding failed.
        ScenarioState.recordTransportError(error.toString());
        return error instanceof RuntimeException ? (RuntimeException) error : new IllegalStateException(error);
    }

    /** Appends the GraphBinary type name to the server's hexadecimal type code. */
    static String nameGraphBinaryType(final String message) {
        if (message == null) return "";
        final Matcher matcher = GRAPHBINARY_TYPE.matcher(message);
        if (!matcher.find()) return message;
        final int code = Integer.parseInt(matcher.group(1), 16);
        for (DataType type : DataType.values()) {
            if (type.getCodeByte() == (byte) code) {
                return message.substring(0, matcher.end()) + " (" + type + ")" + message.substring(matcher.end());
            }
        }
        return message;
    }

    /** Delegating traversal that records errors surfaced while results stream back. */
    private static final class Recorded<S, E> extends AbstractRemoteTraversal<S, E> {
        private final RemoteTraversal<S, E> delegate;

        @SuppressWarnings("unchecked")
        Recorded(final RemoteTraversal<?, E> delegate) {
            this.delegate = (RemoteTraversal<S, E>) delegate;
        }

        @Override
        public Traverser.Admin<E> nextTraverser() {
            if (delegate == null) throw new NoSuchElementException();
            try {
                return delegate.nextTraverser();
            } catch (NoSuchElementException e) {
                throw e;
            } catch (RuntimeException e) {
                throw record(e);
            }
        }

        @Override
        public boolean hasNext() {
            if (delegate == null) return false;
            try {
                return delegate.hasNext();
            } catch (RuntimeException e) {
                throw record(e);
            }
        }

        @Override
        public E next() {
            if (delegate == null) throw new NoSuchElementException();
            try {
                return delegate.next();
            } catch (NoSuchElementException e) {
                throw e;
            } catch (RuntimeException e) {
                throw record(e);
            }
        }

        @Override
        public TraversalSideEffects getSideEffects() {
            return delegate == null ? super.getSideEffects() : delegate.getSideEffects();
        }
    }
}
