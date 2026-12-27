package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.util.Map;
import java.util.TreeMap;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.RegistryLayer;

public class Tags implements Main.Extractor {

    private final MinecraftServer server;

    public Tags(MinecraftServer server) {
        this.server = server;
    }

    @Override
    public String fileName() {
        return "tags.json";
    }

    @Override
    public JsonElement extract() {
        var tagsJson = new JsonObject();

        var registryTags = new TreeMap<String, Map<String, JsonArray>>();
        // Dynamic (worldgen) registries that are networked, mirroring the
        // first half of vanilla's RegistrySynchronization.networkSafeRegistries.
        server.registryAccess()
                .registries()
                .filter(entry -> RegistrySynchronization.isNetworkable(entry.key()))
                .forEach(
                        entry -> {
                            var serialized = serializeTags(entry.value(), true);
                            if (!serialized.isEmpty()) {
                                registryTags.put(entry.key().identifier().toString(), serialized);
                            }
                        });
        // Static registries (blocks, items, entity types, ...) are always
        // synced wholesale, mirroring the second half of
        // networkSafeRegistries. Without these, clients fail to resolve
        // tag references (e.g. #minecraft:enchantable/*) inside synced
        // registry entries and disconnect during configuration.
        server.registries()
                .getLayer(RegistryLayer.STATIC)
                .registries()
                .forEach(
                        entry -> {
                            var serialized = serializeTags(entry.value(), false);
                            if (!serialized.isEmpty()) {
                                registryTags.putIfAbsent(
                                        entry.key().identifier().toString(), serialized);
                            }
                        });

        for (var registry : registryTags.entrySet()) {
            var tagGroupTagsJson = new JsonObject();

            for (var tag : registry.getValue().entrySet()) {
                tagGroupTagsJson.add(tag.getKey(), tag.getValue());
            }

            tagsJson.add(registry.getKey(), tagGroupTagsJson);
        }

        return tagsJson;
    }

    private static <T> Map<String, JsonArray> serializeTags(Registry<T> registry, boolean dynamic) {
        Map<String, JsonArray> map = new TreeMap<>();
        registry.getTags()
                .forEach(
                        tag -> {
                            var holders = tag.stream().toList();
                            JsonArray entries = new JsonArray(holders.size());
                            for (var holder : holders) {
                                if (!holder.isBound()) {
                                    throw new IllegalStateException(
                                            "Can't serialize unregistered value " + holder);
                                }
                                // ChunkEdge assigns dynamic IDs after startup customizations.
                                if (dynamic) {
                                    entries.add(
                                            holder.unwrapKey()
                                                    .orElseThrow()
                                                    .identifier()
                                                    .toString());
                                } else {
                                    entries.add(registry.getId(holder.value()));
                                }
                            }
                            map.put(tag.key().location().toString(), entries);
                        });
        return map;
    }
}
