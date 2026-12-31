package com.chunkedge.extractor.extractors;

import com.chunkedge.extractor.Main;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import java.util.List;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.server.packs.resources.ResourceManager;
import net.minecraft.tags.TagLoader;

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

        // Only the base pack defines vanilla tags, even if the extractor world enables experiments.
        try (var vanilla =
                new MultiPackResourceManager(
                        PackType.SERVER_DATA,
                        List.of(ServerPacksSource.createVanillaPackSource().fullResources()))) {
            for (var entry :
                    RegistrySynchronization.networkSafeRegistries(server.registries()).toList()) {
                boolean dynamic = RegistrySynchronization.isNetworkable(entry.key());
                var tags = serializeTags(entry.value(), dynamic, vanilla);
                // Omit registries without tags but keep named tags with no members.
                if (!tags.isEmpty()) {
                    var groups = dynamic ? dynamicGroups : staticGroups;
                    groups.add(entry.key().identifier().toString(), tags);
                }
            }
        }

        return tagsJson;
    }

    private <T> JsonObject serializeTags(
            Registry<T> registry, boolean dynamic, ResourceManager vanilla) {
        // Fabric merges aliases in the live registry. Resolve the tag files directly so convention
        // tags can reference vanilla tags without changing their members or order.
        var loader =
                new TagLoader<>(
                        TagLoader.ElementLookup.fromFrozenRegistry(registry),
                        Registries.tagsDirPath(registry.key()));
        var definitions = loader.load(server.getResourceManager());
        definitions.keySet().removeIf(id -> Identifier.DEFAULT_NAMESPACE.equals(id.getNamespace()));
        definitions.putAll(loader.load(vanilla));

        var tags = new JsonObject();
        loader.build(definitions)
                .forEach(
                        (id, holders) -> {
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
                            tags.add(id.toString(), entries);
                        });
        return tags;
    }
}
