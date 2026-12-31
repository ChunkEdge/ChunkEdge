package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.resources.RegistryValidator;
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
            if (RegistryValidator.NON_EMPTY.equals(registry.validator())) {
                entries.put(registry.key().identifier().toString(), new TreeSet<>());
            }
        }

        BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(
                RecordingLookup.provider(server, entries));

        var result = new JsonObject();
        entries.forEach(
                (registry, names) -> {
                    var values = new JsonArray();
                    names.forEach(values::add);
                    result.add(registry, values);
                });
        return result;
    }
}
