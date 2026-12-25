package org.falkordb.gremlin.compat;

import com.google.inject.AbstractModule;
import com.google.inject.Guice;
import com.google.inject.Stage;
import io.cucumber.guice.CucumberModules;
import org.apache.tinkerpop.gremlin.features.AbstractGuiceFactory;
import org.apache.tinkerpop.gremlin.features.World;

/** Supplies {@link FalkorWorld} to the upstream TinkerPop {@code StepDefinition}. */
public final class FalkorObjectFactory extends AbstractGuiceFactory {
    public FalkorObjectFactory() {
        super(Guice.createInjector(Stage.PRODUCTION, CucumberModules.createScenarioModule(), new AbstractModule() {
            @Override
            protected void configure() {
                bind(World.class).toInstance(FalkorWorld.instance());
            }
        }));
    }
}
