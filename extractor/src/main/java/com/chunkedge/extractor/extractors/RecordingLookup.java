package com.chunkedge.extractor.extractors;

import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.TreeSet;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.HolderLookup.RegistryLookup;
import net.minecraft.core.RegistrySynchronization;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.MinecraftServer;

record RecordingLookup<T>(RegistryLookup<T> parent, Map<String, Set<String>> entries)
        implements RegistryLookup.Delegate<T> {

    static HolderLookup.Provider provider(
            MinecraftServer server, Map<String, Set<String>> entries) {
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
        return HolderLookup.Provider.create(lookups);
    }

    @Override
    public Optional<Holder.Reference<T>> get(ResourceKey<T> id) {
        entries.computeIfAbsent(key().identifier().toString(), ignored -> new TreeSet<>())
                .add(id.identifier().toString());
        return parent.get(id);
    }
}
