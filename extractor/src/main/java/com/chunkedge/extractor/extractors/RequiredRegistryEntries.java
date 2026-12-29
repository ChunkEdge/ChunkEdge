package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.HolderLookup.RegistryLookup;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.resources.RegistryValidator;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.MinecraftServer;

/** Each listed registry must be nonempty and contain the entries used by default components. */
public record RequiredRegistryEntries(MinecraftServer server) implements Main.Extractor {
    @Override
    public String fileName() {
        return "required_registry_entries.json";
    }

    @Override
    public JsonElement extract() {
        Map<String, Set<String>> entries = new TreeMap<>();
        for (var registry : RegistryDataLoader.SYNCHRONIZED_REGISTRIES) {
            if (registry.validator() == RegistryValidator.NON_EMPTY) {
                entries.put(registry.key().identifier().toString(), new TreeSet<>());
            }
        }

        var lookups =
                server.registryAccess()
                        .listRegistries()
                        .map(
                                registry -> {
                                    if (!RegistrySynchronization.isNetworkable(registry.key())) {
                                        return registry;
                                    }
                                    return new RecordingLookup<>(registry, entries);
                                });
        BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(HolderLookup.Provider.create(lookups));

        var result = new JsonObject();
        entries.forEach(
                (registry, names) -> {
                    var values = new JsonArray();
                    names.forEach(values::add);
                    result.add(registry, values);
                });
        return result;
    }

    private record RecordingLookup<T>(RegistryLookup<T> parent, Map<String, Set<String>> entries)
            implements RegistryLookup.Delegate<T> {
        @Override
        public Optional<Holder.Reference<T>> get(ResourceKey<T> id) {
            entries.computeIfAbsent(key().identifier().toString(), ignored -> new TreeSet<>())
                    .add(id.identifier().toString());
            return parent.get(id);
        }
    }
}
