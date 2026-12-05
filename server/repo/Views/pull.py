from rest_framework import status
from rest_framework.response import Response
from django.http import Http404, FileResponse, HttpResponse
from django.shortcuts import get_object_or_404
from repo import models
import os
from accounts.common import BaseCliView


class ManifestDownloadView(BaseCliView):
    def get(self, request):
        repository = request.GET.get("repository")
        reference = request.GET.get("reference")
        if not reference:
            return Response({"error": "reference is required"}, status=status.HTTP_400_BAD_REQUEST)
        repo = get_object_or_404(
            models.Repository, name=repository, created_by=request.user
        )
        if reference.startswith("sha256:"):
            link = get_object_or_404(
                models.RepositoryManifest, repository=repo,manifest_id=reference
            )
            manifest=link.manifest
        else:
            tag = get_object_or_404(
                models.Tag,
                repository=repo,
                name=reference)
            manifest = tag.manifest
        response = HttpResponse(
            manifest.content,
            content_type=manifest.media_type,
            status=status.HTTP_200_OK,
        )

        response["Content-Digest"] = manifest.digest

        return response


class BlobDownloadView(BaseCliView):

    def get_blob(self, user, repository, digest):
        repo = get_object_or_404(models.Repository, name=repository, created_by=user)
        link = get_object_or_404(
            models.RepositoryBlob, repository=repo, blob__digest=digest
        )
        blob=link.blob
        if not os.path.isfile(blob.storage_path):
            #TODO: need to log this if a file is missing in the server
            raise Http404("Blob file not found")

        return blob

    def get(self, request):
        repository = request.GET.get("repository")
        digest = request.GET.get("digest")
        blob = self.get_blob(request.user, repository, digest)

        response = FileResponse(
            open(blob.storage_path, "rb"), content_type="application/octet-stream",status=200
        )

        response["Content-Length"] = str(blob.size)
        response["Content-Digest"] = blob.digest

        return response

    def head(self, request):
        repository = request.GET.get("repository")
        digest = request.GET.get("digest")
        blob = self.get_blob(request.user, repository, digest)

        response = HttpResponse(status=200)
        response["Content-Type"] = "application/octet-stream"
        response["Content-Length"] = str(blob.size)
        response["Content-Digest"] = blob.digest

        return response


class TagListView(BaseCliView):

    def get(self, request):
        repository = request.GET.get("repository")
        repo = get_object_or_404(
            models.Repository, name=repository, created_by=request.user
        )

        tags = (
            models.Tag.objects.filter(
                repository=repo  # no need for access control here
            )
            .order_by("name")
            .values_list("name", flat=True)
        )

        return Response(
            {"name": repo.name, "tags": list(tags)}, status=status.HTTP_200_OK
        )
