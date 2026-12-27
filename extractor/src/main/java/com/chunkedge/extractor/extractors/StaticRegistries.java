package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.RegistryLayer;

public record StaticRegistries(MinecraftServer server) implements Main.Extractor {
    @Override
    public String fileName() {
        return "static_registries.json";
    }

    @Override
    public JsonElement extract() {
        // ChunkEdge needs every static registry name to validate user-defined tags,
        // including registries for which vanilla defines no tags.
        var names = new JsonArray();
        server.registries()
                .getLayer(RegistryLayer.STATIC)
                .registries()
                .map(entry -> entry.key().identifier().toString())
                .sorted()
                .forEach(names::add);
        return names;
    }
}
