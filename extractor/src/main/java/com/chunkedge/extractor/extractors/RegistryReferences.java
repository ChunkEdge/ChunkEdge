package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.mojang.serialization.JsonOps;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.MinecraftServer;

/** Find holder references by decoding the same entries that clients receive. */
public record RegistryReferences(MinecraftServer server) implements Main.Extractor {
    private static final int UNIQUE_PATH_COUNT = 1;

    @Override
    public String fileName() {
        return "registry_references.json";
    }

    @Override
    public JsonElement extract() {
        var result = new JsonObject();
        Map<String, Set<String>> lookups = new HashMap<>();
        var ops =
                RecordingLookup.provider(server, lookups)
                        .createSerializationContext(JsonOps.INSTANCE);
        for (var registry : RegistryDataLoader.SYNCHRONIZED_REGISTRIES) {
            var fields = new JsonObject();
            for (var entry : PacketRegistries.mapJson(registry, server).entrySet()) {
                lookups.clear();
                var value = entry.getValue();
                registry.elementCodec().parse(ops, value).getOrThrow();
                lookups.forEach(
                        (target, names) -> {
                            for (String name : names) {
                                Set<String> paths = new HashSet<>();
                                findPaths(value, name, "", paths);
                                if (paths.size() != UNIQUE_PATH_COUNT) {
                                    throw new IllegalStateException(
                                            "Cannot locate "
                                                    + target
                                                    + " reference "
                                                    + name
                                                    + " in "
                                                    + entry.getKey()
                                                    + ": "
                                                    + paths);
                                }
                                String path = paths.iterator().next();
                                if (fields.has(path)
                                        && !fields.get(path).getAsString().equals(target)) {
                                    throw new IllegalStateException(
                                            "Ambiguous registry reference at " + path);
                                }
                                fields.addProperty(path, target);
                            }
                        });
            }
            if (!fields.isEmpty()) {
                result.add(registry.key().identifier().toString(), fields);
            }
        }
        return result;
    }

    // List order and length can change during setup, so match every element.
    private static void findPaths(JsonElement value, String name, String path, Set<String> paths) {
        if (value.isJsonObject()) {
            value.getAsJsonObject()
                    .entrySet()
                    .forEach(
                            field ->
                                    findPaths(
                                            field.getValue(),
                                            name,
                                            path + "/" + field.getKey(),
                                            paths));
        } else if (value.isJsonArray()) {
            value.getAsJsonArray().forEach(item -> findPaths(item, name, path + "/*", paths));
        } else if (value.isJsonPrimitive() && name.equals(value.getAsString())) {
            paths.add(path);
        }
    }
}
