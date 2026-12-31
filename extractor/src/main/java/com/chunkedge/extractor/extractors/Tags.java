package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.server.MinecraftServer;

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
        var dynamicGroups = new JsonObject();
        var staticGroups = new JsonObject();
        tagsJson.add("dynamic", dynamicGroups);
        tagsJson.add("static_groups", staticGroups);

        // Like vanilla, omit registries without tags but keep named tags with no members.
        RegistrySynchronization.networkSafeRegistries(server.registries())
                .forEach(
                        entry -> {
                            boolean dynamic = RegistrySynchronization.isNetworkable(entry.key());
                            var tags = serializeTags(entry.value(), dynamic);
                            if (!tags.isEmpty()) {
                                var groups = dynamic ? dynamicGroups : staticGroups;
                                groups.add(entry.key().identifier().toString(), tags);
                            }
                        });

        return tagsJson;
    }

    private static <T> JsonObject serializeTags(Registry<T> registry, boolean dynamic) {
        var tags = new JsonObject();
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
                            tags.add(tag.key().location().toString(), entries);
                        });
        return tags;
    }
}
